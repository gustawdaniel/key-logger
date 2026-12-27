use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};
use rusqlite::{params, Connection};

use crate::events::KeyEvent;
use crate::filter::{PendingEntry, SecretFilter};

fn load_blacklist() -> Vec<String> {
    let custom_path = env::var("KEYLOGGER_BLACKLIST_PATH").ok();
    let home_dir = env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let default_path = PathBuf::from(home_dir)
        .join(".config")
        .join("rust-keylogger")
        .join("blacklist.txt");

    let path = custom_path.map(PathBuf::from).unwrap_or(default_path);

    if let Ok(content) = fs::read_to_string(&path) {
        let list: Vec<String> = content
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        list
    } else {
        // Bez pliku keylogger działa, ale zapisuje wszystko — mówimy o tym głośno,
        // bo „cichy brak” blacklisty wygląda jak poprawna konfiguracja.
        println!(
            "[rust-keylogger] Brak pliku blacklisty ({}). Zapisuję wszystkie okna; utwórz plik, np. z blacklist.example.txt.",
            path.display()
        );
        Vec::new()
    }
}

fn key_name_to_char(key_name: &str, is_shift: bool) -> Option<char> {
    if is_shift {
        match key_name {
            "1" => Some('!'),
            "2" => Some('@'),
            "3" => Some('#'),
            "4" => Some('$'),
            "5" => Some('%'),
            "6" => Some('^'),
            "7" => Some('&'),
            "8" => Some('*'),
            "9" => Some('('),
            "0" => Some(')'),
            "minus" => Some('_'),
            "equal" => Some('+'),
            "bracketleft" => Some('{'),
            "bracketright" => Some('}'),
            "semicolon" => Some(':'),
            "apostrophe" => Some('"'),
            "grave" => Some('~'),
            "backslash" => Some('|'),
            "comma" => Some('<'),
            "period" => Some('>'),
            "slash" | "question" => Some('?'),
            "numbersign" => Some('#'),
            s if s.len() == 1 => s.chars().next().map(|c| c.to_ascii_uppercase()),
            _ => None,
        }
    } else {
        match key_name {
            "space" => Some(' '),
            "Return" => Some('\n'),
            "Tab" => Some('\t'),
            "minus" => Some('-'),
            "equal" => Some('='),
            "semicolon" => Some(';'),
            "apostrophe" => Some('\''),
            "grave" => Some('`'),
            "backslash" => Some('\\'),
            "comma" => Some(','),
            "period" => Some('.'),
            "slash" => Some('/'),
            "numbersign" => Some('#'),
            s if s.len() == 1 => s.chars().next().map(|c| c.to_ascii_lowercase()),
            _ => None,
        }
    }
}

pub fn start_db_thread(rx: Receiver<KeyEvent>) {
    thread::spawn(move || {
        let db_path = env::var("KEYLOGGER_DB_PATH").unwrap_or_else(|_| {
            let home_dir = env::var("HOME").unwrap_or_else(|_| ".".to_string());
            let path = PathBuf::from(home_dir)
                .join(".local")
                .join("share")
                .join("rust-keylogger");

            if let Err(e) = std::fs::create_dir_all(&path) {
                eprintln!("Błąd podczas tworzenia katalogu na bazę {}: {}", path.display(), e);
            }

            path.join("keylog.db").to_string_lossy().into_owned()
        });

        println!("Baza SQLite: {}", db_path);

        let mut conn = match Connection::open(&db_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Nie udało się połączyć z bazą danych: {}", e);
                return;
            }
        };

        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");

        if let Err(e) = conn.execute(
            "CREATE TABLE IF NOT EXISTS keystrokes (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp INTEGER NOT NULL,
                event_type TEXT NOT NULL,
                key_name TEXT NOT NULL,
                keycode INTEGER NOT NULL
            )",
            [],
        ) {
            eprintln!("Nie udało się utworzyć tabeli keystrokes: {}", e);
            return;
        }

        let mut blacklist = load_blacklist();
        println!("[rust-keylogger] Wzorce czarnej listy: {}", blacklist.len());
        let mut last_blacklist_reload = Instant::now();
        let mut is_shift = false;
        let mut filter = SecretFilter::default();

        let flush_to_db = |conn: &mut Connection, items: Vec<PendingEntry>| {
            if items.is_empty() {
                return;
            }
            if let Ok(tx) = conn.transaction() {
                {
                    let mut stmt = match tx.prepare_cached(
                        "INSERT INTO keystrokes (timestamp, event_type, key_name, keycode) VALUES (?1, ?2, ?3, ?4)"
                    ) {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln!("Błąd prepare statement: {}", e);
                            return;
                        }
                    };
                    for item in items {
                        if let Err(e) = stmt.execute(params![item.ts, item.event_type, item.key_name, item.keycode]) {
                            eprintln!("Błąd wstawiania do bazy danych: {}", e);
                        }
                    }
                }
                let _ = tx.commit();
            }
        };

        loop {
            // Przeładuj czarną listę co 30 sekund
            if last_blacklist_reload.elapsed() > Duration::from_secs(30) {
                let fresh = load_blacklist();
                if fresh.len() != blacklist.len() {
                    println!("[rust-keylogger] Wzorce czarnej listy: {}", fresh.len());
                }
                blacklist = fresh;
                last_blacklist_reload = Instant::now();
            }

            // Szybki timeout 80ms — bez zauważalnego delaya dla człowieka
            match rx.recv_timeout(Duration::from_millis(80)) {
                Ok(event) => {
                    let ts = match event.timestamp.duration_since(UNIX_EPOCH) {
                        Ok(n) => n.as_millis() as i64,
                        Err(_) => 0,
                    };

                    if event.key_name == "Shift_L" || event.key_name == "Shift_R" {
                        is_shift = event.event_type == "PRESS";
                    }

                    let ch = if event.event_type == "PRESS" {
                        key_name_to_char(&event.key_name, is_shift)
                    } else {
                        None
                    };

                    let entry = PendingEntry {
                        ts,
                        event_type: event.event_type.to_string(),
                        key_name: event.key_name,
                        keycode: event.keycode,
                        ch,
                    };
                    flush_to_db(&mut conn, filter.push(entry, &blacklist));
                }
                Err(RecvTimeoutError::Timeout) => {
                    flush_to_db(&mut conn, filter.idle(&blacklist));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    flush_to_db(&mut conn, filter.finish(&blacklist));
                    break;
                }
            }
        }
    });
}

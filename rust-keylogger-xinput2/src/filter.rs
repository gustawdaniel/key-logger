//! Filtr czarnej listy: hasła nie mogą trafić do bazy ani wciśnięciami, ani puszczeniami klawiszy.
//! Plik jest identyczny w rust-keylogger-rdev (macOS) i rust-keylogger-xinput2 (Linux).

#[derive(Debug, Clone, PartialEq)]
pub struct PendingEntry {
    pub ts: i64,
    pub event_type: String,
    pub key_name: String,
    pub keycode: u32,
    pub ch: Option<char>,
}

impl PendingEntry {
    fn is_shift(&self) -> bool {
        self.key_name == "Shift_L" || self.key_name == "Shift_R"
    }
}

/// Bufor zdarzeń, który oddaje do zapisu tylko to, co na pewno nie jest częścią hasła.
#[derive(Default)]
pub struct SecretFilter {
    buffer: Vec<PendingEntry>,
    /// Klawisze wyciętego hasła, których puszczenie jeszcze nie nadeszło.
    muted_releases: Vec<u32>,
}

impl SecretFilter {
    /// Przyjmuje zdarzenie i zwraca wpisy gotowe do zapisu.
    pub fn push(&mut self, entry: PendingEntry, secrets: &[String]) -> Vec<PendingEntry> {
        if let Some(i) = self.muted_releases.iter().position(|k| *k == entry.keycode) {
            if entry.event_type == "RELEASE" {
                self.muted_releases.remove(i);
                return Vec::new();
            }
        }
        self.buffer.push(entry);
        self.scrub(secrets, false);

        let text = self.text();
        let held = longest_matching_prefix_len(&text, secrets);
        if held == 0 {
            return std::mem::take(&mut self.buffer);
        }
        let safe = text.len() - held;
        let split = self
            .buffer
            .iter()
            .enumerate()
            .filter(|(_, e)| e.ch.is_some())
            .nth(safe)
            .map_or(0, |(i, _)| i);
        self.buffer.drain(..split).collect()
    }

    /// Przerwa w pisaniu: początek hasła zostaje w buforze, chyba że bufor urósł ponad miarę.
    pub fn idle(&mut self, secrets: &[String]) -> Vec<PendingEntry> {
        // Znak to do 4 wpisów (klawisz i Shift, wciśnięcie i puszczenie).
        let longest = secrets.iter().map(String::len).max().unwrap_or(0);
        if longest_matching_prefix_len(&self.text(), secrets) == 0
            || self.buffer.len() > 32.max(longest * 4)
        {
            return self.finish(secrets);
        }
        Vec::new()
    }

    /// Oddaje wszystko poza pełnymi hasłami.
    pub fn finish(&mut self, secrets: &[String]) -> Vec<PendingEntry> {
        self.scrub(secrets, true);
        std::mem::take(&mut self.buffer)
    }

    fn text(&self) -> String {
        self.buffer.iter().filter_map(|e| e.ch).collect()
    }

    fn scrub(&mut self, secrets: &[String], force: bool) {
        loop {
            let text = self.text();
            // Najdłuższe pasujące hasło, żeby po krótszym nie została końcówka dłuższego.
            let Some((pos, len)) = secrets
                .iter()
                .filter(|s| !s.is_empty())
                .filter_map(|s| text.find(s.as_str()).map(|p| (p, s.len())))
                .max_by_key(|(_, len)| *len)
            else {
                return;
            };
            // Krótsze hasło może być początkiem dłuższego: poczekaj na następny znak.
            if !force {
                let held = longest_matching_prefix_len(&text, secrets);
                let start = text.len() - held;
                let tail = &text[start..];
                if start <= pos && secrets.iter().any(|s| s.len() > held && s.starts_with(tail)) {
                    return;
                }
            }
            self.cut(pos, len);
            println!("[rust-keylogger] [ANONIMIZACJA] Wycięto hasło z czarnej listy.");
        }
    }

    /// Usuwa znaki `pos..pos+len` razem z puszczeniami tych klawiszy i Shiftem.
    fn cut(&mut self, pos: usize, len: usize) {
        let chars: Vec<usize> = (0..self.buffer.len())
            .filter(|i| self.buffer[*i].ch.is_some())
            .collect();
        let (first, last) = (chars[pos], chars[pos + len - 1]);
        let mut waiting: Vec<u32> = Vec::new();
        let mut kept = Vec::with_capacity(self.buffer.len());
        for (i, e) in std::mem::take(&mut self.buffer).into_iter().enumerate() {
            if (first..=last).contains(&i) && e.ch.is_some() {
                if !waiting.contains(&e.keycode) {
                    waiting.push(e.keycode);
                }
            } else if (first..=last).contains(&i) && e.is_shift() {
                // układ Shiftów zdradza wielkość liter
            } else if i > first && e.event_type == "RELEASE" && waiting.contains(&e.keycode) {
                waiting.retain(|k| *k != e.keycode);
            } else {
                kept.push(e);
            }
        }
        self.buffer = kept;
        for k in waiting {
            if !self.muted_releases.contains(&k) {
                self.muted_releases.push(k);
            }
        }
    }
}

/// Długość najdłuższego sufiksu `text`, który jest prefiksem dowolnego hasła.
fn longest_matching_prefix_len(text: &str, secrets: &[String]) -> usize {
    (1..=text.len())
        .rev()
        .find(|len| {
            let suffix = &text[text.len() - len..];
            secrets.iter().any(|s| s.starts_with(suffix))
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Wartości testowe, nie prawdziwe hasła.
    fn secrets(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn ev(kind: &str, c: char) -> PendingEntry {
        PendingEntry {
            ts: 0,
            event_type: kind.into(),
            key_name: c.to_string(),
            keycode: c as u32,
            ch: (kind == "PRESS").then_some(c),
        }
    }

    fn type_text(f: &mut SecretFilter, text: &str, s: &[String]) -> Vec<PendingEntry> {
        let mut out = Vec::new();
        for c in text.chars() {
            out.extend(f.push(ev("PRESS", c), s));
            out.extend(f.idle(s));
            out.extend(f.push(ev("RELEASE", c), s));
            out.extend(f.idle(s));
        }
        out
    }

    fn keys(out: &[PendingEntry], kind: &str) -> String {
        out.iter().filter(|e| e.event_type == kind).map(|e| e.key_name.as_str()).collect()
    }

    #[test]
    fn removes_presses_and_releases() {
        let s = secrets(&["9876", "9876-x"]);
        for typed in ["9876", "9876-x"] {
            let mut f = SecretFilter::default();
            let mut out = type_text(&mut f, &format!("ab{typed}cd"), &s);
            out.extend(f.finish(&s));
            assert_eq!(keys(&out, "PRESS"), "abcd");
            assert_eq!(keys(&out, "RELEASE"), "abcd");
        }
    }

    #[test]
    fn overlapping_keys_do_not_leak_late_releases() {
        let s = secrets(&["9876"]);
        let mut f = SecretFilter::default();
        let mut out = Vec::new();
        for c in "9876".chars() {
            out.extend(f.push(ev("PRESS", c), &s));
        }
        for c in "9876".chars() {
            out.extend(f.push(ev("RELEASE", c), &s));
        }
        assert!(out.is_empty());
        assert_eq!(keys(&type_text(&mut f, "9", &secrets(&[])), "RELEASE"), "9");
    }

    #[test]
    fn long_secret_with_shift_and_pauses() {
        // Składane z powtórzeń, żeby skaner sekretów nie brał tego za prawdziwy klucz.
        let secret = &format!("4321{}", "Ab".repeat(8));
        let s = secrets(&[secret.as_str()]);
        let mut f = SecretFilter::default();
        let mut out = Vec::new();
        let shift = |kind: &str| PendingEntry { key_name: "Shift_L".into(), keycode: 1, ch: None, ..ev(kind, ' ') };
        for c in secret.chars() {
            if c.is_uppercase() {
                out.extend(f.push(shift("PRESS"), &s));
            }
            out.extend(type_text(&mut f, &c.to_string(), &s));
            if c.is_uppercase() {
                out.extend(f.push(shift("RELEASE"), &s));
            }
        }
        out.extend(f.finish(&s));
        assert!(out.iter().all(|e| e.is_shift()), "{out:?}");
    }

    #[test]
    fn ordinary_text_is_unchanged_and_immediate() {
        let s = secrets(&["9876"]);
        let mut f = SecretFilter::default();
        assert_eq!(keys(&type_text(&mut f, "hello", &s), "PRESS"), "hello");
        let mut out = type_text(&mut f, "98 987", &s);
        out.extend(f.finish(&s));
        assert_eq!(keys(&out, "PRESS"), "98 987");
        assert_eq!(keys(&out, "RELEASE"), "98 987");
    }
}

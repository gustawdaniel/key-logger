#!/usr/bin/env python3
"""
scrub_secrets.py — usuwa hasła z czarnej listy z zapisanej historii klawiszy (SQLite i ClickHouse).

Bez --apply tylko liczy trafienia. Nigdy nie wypisuje haseł ani ich długości.

  scrub_secrets.py                    # policz w lokalnej bazie
  scrub_secrets.py --apply            # usuń z lokalnej bazy
  CLICKHOUSE_CMD="clickhouse-client" scrub_secrets.py --clickhouse [--apply]

CLICKHOUSE_CMD to polecenie, które czyta SQL ze stdin, np. "ssh host clickhouse-client".
"""
import argparse
import os
import shlex
import sqlite3
import subprocess
import sys
from collections import defaultdict

BLACKLIST_PATH = os.getenv("KEYLOGGER_BLACKLIST_PATH", os.path.expanduser("~/.config/rust-keylogger/blacklist.txt"))
DB_PATH = os.getenv("KEYLOGGER_DB_PATH", os.path.expanduser("~/.local/share/rust-keylogger/keylog.db"))
CLICKHOUSE_DB = os.getenv("CLICKHOUSE_DB", "brain_events")

SHIFT = {"Shift_L", "Shift_R"}
NAMED = {
    "space": " ", "minus": "-", "equal": "=", "semicolon": ";", "apostrophe": "'", "grave": "`",
    "backslash": "\\", "comma": ",", "period": ".", "slash": "/", "question": "/", "numbersign": "3",
    "underscore": "-", "bracketleft": "[", "bracketright": "]",
}
# Porównujemy klawisze, nie znaki: '!' to klawisz 1, 'A' to klawisz a. Dzięki temu działa to także
# dla puszczeń, przy których stan Shifta jest niepewny.
UNSHIFT = dict(zip('!@#$%^&*()_+{}:"~|<>?', "1234567890-=[];'`\\,./"))


def load_blacklist() -> list[str]:
    try:
        with open(BLACKLIST_PATH, encoding="utf-8") as f:
            return [l.strip() for l in f if l.strip() and not l.lstrip().startswith("#")]
    except FileNotFoundError:
        return []


def key_of_name(name: str) -> str:
    return name.lower() if len(name) == 1 else NAMED.get(name, "")


def keys_of_secret(secret: str) -> str:
    return "".join(UNSHIFT.get(c, c.lower()) for c in secret)


def find_secret_rows(rows, secrets):
    """rows: (id, event_type, key_name) w kolejności czasu. Zwraca (zbiór id, liczba trafień)."""
    patterns = [keys_of_secret(s) for s in secrets]
    doomed, hits = set(), 0
    for kind, other in (("PRESS", "RELEASE"), ("RELEASE", "PRESS")):
        stream = [(i, k) for i, (_, ev, name) in enumerate(rows) if ev == kind and (k := key_of_name(name))]
        text = "".join(k for _, k in stream)
        for pattern in patterns:
            pos = text.find(pattern)
            while pos != -1:
                hits += 1
                span = [i for i, _ in stream[pos:pos + len(pattern)]]
                # Druga połowa każdego naciśnięcia i Shift w tym fragmencie też zdradzają hasło.
                for i in span:
                    doomed.add(i)
                    step = 1 if kind == "PRESS" else -1
                    j = i + step
                    while 0 <= j < len(rows) and abs(j - i) < 40:
                        if rows[j][2].lower() == rows[i][2].lower():
                            if rows[j][1] == other:
                                doomed.add(j)
                            break
                        j += step
                doomed.update(i for i in range(span[0], span[-1] + 1) if rows[i][2] in SHIFT)
                pos = text.find(pattern, pos + len(pattern))
    return {rows[i][0] for i in doomed}, hits


def scrub_sqlite(secrets, apply: bool) -> None:
    conn = sqlite3.connect(DB_PATH, timeout=30)
    rows = conn.execute("SELECT id, event_type, key_name FROM keystrokes ORDER BY id").fetchall()
    ids, hits = find_secret_rows(rows, secrets)
    print(f"[sqlite] wierszy: {len(rows)}, trafień: {hits}, do usunięcia: {len(ids)}")
    if apply and ids:
        conn.execute("PRAGMA secure_delete = ON")
        conn.executemany("DELETE FROM keystrokes WHERE id = ?", [(i,) for i in ids])
        conn.commit()
        conn.execute("VACUUM")
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        print(f"[sqlite] usunięto {len(ids)} wierszy")
    conn.close()


def clickhouse(sql: str) -> str:
    cmd = shlex.split(os.environ.get("CLICKHOUSE_CMD", "clickhouse-client"))
    res = subprocess.run(cmd, input=sql, capture_output=True, text=True)
    if res.returncode != 0:
        sys.exit(f"[clickhouse] błąd: {res.stderr.strip()[:500]}")
    return res.stdout


def scrub_clickhouse(secrets, apply: bool) -> None:
    db = CLICKHOUSE_DB
    raw = clickhouse(f"SELECT host, toUnixTimestamp64Milli(ts), event_type, key_name "
                     f"FROM {db}.keystrokes ORDER BY host, ts FORMAT TSV")
    by_host = defaultdict(list)
    for line in raw.splitlines():
        host, ts, event_type, name = line.split("\t")
        by_host[host].append(((int(ts), event_type, name), event_type, name))
    for host, rows in by_host.items():
        found, hits = find_secret_rows(rows, secrets)
        print(f"[clickhouse] {host or '(bez nazwy)'}: wierszy: {len(rows)}, trafień: {hits}, do usunięcia: {len(found)}")
        if not (apply and found):
            continue
        q = lambda s: "'" + s.replace("\\", "\\\\").replace("'", "\\'") + "'"
        items = sorted(found)
        for i in range(0, len(items), 5000):
            keys = ",".join(f"({ts},{q(ev)},{q(name)})" for ts, ev, name in items[i:i + 5000])
            clickhouse(
                f"SET max_query_size = 10000000;\n"
                f"ALTER TABLE {db}.keystrokes DELETE WHERE host = {q(host)} "
                f"AND (toUnixTimestamp64Milli(ts), event_type, key_name) IN ({keys}) SETTINGS mutations_sync = 1;\n"
                f"ALTER TABLE {db}.otel_logs DELETE WHERE LogAttributes['log_type'] = 'keystroke' "
                f"AND ResourceAttributes['host.name'] = {q(host)} "
                f"AND (toUnixTimestamp64Milli(Timestamp), LogAttributes['event_type'], LogAttributes['key_name']) IN ({keys}) "
                f"SETTINGS mutations_sync = 1;")
        print(f"[clickhouse] {host or '(bez nazwy)'}: usunięto")


def main() -> None:
    p = argparse.ArgumentParser(description="Usuwa hasła z czarnej listy z historii klawiszy.")
    p.add_argument("--clickhouse", action="store_true", help="czyść ClickHouse zamiast lokalnej bazy")
    p.add_argument("--apply", action="store_true", help="naprawdę usuń (bez tego tylko liczy)")
    args = p.parse_args()
    secrets = load_blacklist()
    if not secrets:
        sys.exit(f"Brak wzorców w {BLACKLIST_PATH}")
    (scrub_clickhouse if args.clickhouse else scrub_sqlite)(secrets, args.apply)


if __name__ == "__main__":
    main()

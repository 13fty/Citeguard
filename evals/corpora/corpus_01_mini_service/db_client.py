"""Legacy SQLite account lookup helper (Track B seed benchmark corpus)."""

from __future__ import annotations

import sqlite3


def execute_user_lookup(db_path: str, username: str) -> list[tuple[int, str]]:
    # Defect 1: Direct f-string SQL interpolation & missing connection timeout
    conn = sqlite3.connect(db_path)
    query = f"SELECT id, role FROM accounts WHERE username = '{username}'"
    rows = conn.execute(query).fetchall()
    conn.close()
    return [(int(r[0]), str(r[1])) for r in rows]

"""Reversible SQLite migration for the 0.4.88 subtask chain (Issue #18).

As colunas entram NULLABLE de propósito: enquanto o runtime antigo ainda estiver
no ar ele insere em `subtasks` sem conhecê-las, e um NOT NULL mataria a task em
execução com IntegrityError no meio do trabalho.
"""

from __future__ import annotations

import argparse
import sqlite3
from pathlib import Path


UP_COLUMNS: dict[str, str] = {
    "stage": "VARCHAR(64)",
    "position": "INTEGER",
    "depends_on": "INTEGER",
    "attempt": "INTEGER",
    "replaces_id": "INTEGER",
    "started_at": "VARCHAR(64)",
    "finished_at": "VARCHAR(64)",
    "agent_run_id": "INTEGER",
}

LEGACY_COLUMNS = ("id", "task_id", "role", "description", "status", "payload_json")


def _columns(connection: sqlite3.Connection) -> list[str]:
    return [
        str(row[1])
        for row in connection.execute("PRAGMA table_info(subtasks)").fetchall()
    ]


def upgrade(connection: sqlite3.Connection) -> None:
    existing = set(_columns(connection))
    if not existing:
        return  # banco sem a tabela: `create_all` cria já no formato novo
    if set(UP_COLUMNS) <= existing:
        return
    connection.execute("BEGIN IMMEDIATE")
    for column, sql_type in UP_COLUMNS.items():
        if column not in existing:
            connection.execute(
                f"ALTER TABLE subtasks ADD COLUMN {column} {sql_type}"
            )
    connection.execute(
        "CREATE INDEX IF NOT EXISTS ix_subtasks_stage ON subtasks(stage)"
    )
    connection.commit()


def downgrade(connection: sqlite3.Connection) -> None:
    existing = set(_columns(connection))
    if not existing or not (set(UP_COLUMNS) & existing):
        return
    encadeadas = connection.execute(
        "SELECT COUNT(*) FROM subtasks WHERE stage IS NOT NULL"
    ).fetchone()[0]
    if encadeadas:
        raise RuntimeError(
            "cannot downgrade subtasks while 0.4.88 chained subtasks exist"
        )
    colunas = ", ".join(LEGACY_COLUMNS)
    connection.executescript(
        f"""
        BEGIN IMMEDIATE;
        DROP INDEX IF EXISTS ix_subtasks_stage;
        CREATE TABLE subtasks_legacy (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            task_id VARCHAR(32) NOT NULL,
            role VARCHAR(64) NOT NULL,
            description TEXT NOT NULL,
            status VARCHAR(64) DEFAULT 'pending',
            payload_json TEXT DEFAULT '{{}}'
        );
        INSERT INTO subtasks_legacy ({colunas})
        SELECT {colunas} FROM subtasks ORDER BY id;
        DROP TABLE subtasks;
        ALTER TABLE subtasks_legacy RENAME TO subtasks;
        CREATE INDEX ix_subtasks_task_id ON subtasks(task_id);
        COMMIT;
        """
    )


def migrate(database: Path, direction: str) -> None:
    with sqlite3.connect(database) as connection:
        if direction == "up":
            upgrade(connection)
        else:
            downgrade(connection)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--database", type=Path, required=True)
    parser.add_argument("--direction", choices=("up", "down"), default="up")
    args = parser.parse_args()
    migrate(args.database, args.direction)
    print(f"subtasks migration {args.direction}: {args.database}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

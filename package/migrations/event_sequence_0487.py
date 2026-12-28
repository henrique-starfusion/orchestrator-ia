"""Reversible SQLite migration for the 0.4.87 workspace event stream."""

from __future__ import annotations

import argparse
import sqlite3
from pathlib import Path


UP_COLUMNS = {
    "event_id",
    "sequence",
    "workspace_id",
    "session_id",
    "run_id",
    "agent_run_id",
}


def _columns(connection: sqlite3.Connection) -> set[str]:
    return {
        str(row[1])
        for row in connection.execute("PRAGMA table_info(task_events)").fetchall()
    }


def _workspace_id(path: str | None) -> str:
    if not path:
        return "__legacy__"
    return str(Path(path).resolve()).replace("\\", "/").casefold()


def upgrade(connection: sqlite3.Connection) -> None:
    if UP_COLUMNS <= _columns(connection):
        return
    connection.create_function("workspace_id", 1, _workspace_id)
    connection.executescript(
        """
        BEGIN IMMEDIATE;
        CREATE TABLE task_events_0487 (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            event_id VARCHAR(64) NOT NULL,
            sequence INTEGER NOT NULL,
            workspace_id TEXT NOT NULL,
            session_id VARCHAR(32),
            run_id VARCHAR(32),
            task_id VARCHAR(32),
            agent_run_id VARCHAR(64),
            timestamp VARCHAR(64) NOT NULL,
            type VARCHAR(64) NOT NULL,
            role VARCHAR(64),
            agent VARCHAR(64),
            data_json TEXT DEFAULT '{}'
        );
        INSERT INTO task_events_0487 (
            id, event_id, sequence, workspace_id, session_id, run_id,
            task_id, agent_run_id, timestamp, type, role, agent, data_json
        )
        SELECT
            event.id,
            printf('legacy-%016x', event.id),
            ROW_NUMBER() OVER (
                PARTITION BY workspace_id(task.project_path)
                ORDER BY event.id
            ),
            workspace_id(task.project_path),
            NULL,
            event.task_id,
            event.task_id,
            NULL,
            event.timestamp,
            event.type,
            event.role,
            event.agent,
            event.data_json
        FROM task_events AS event
        LEFT JOIN tasks AS task ON task.id = event.task_id
        ORDER BY event.id;
        DROP TABLE task_events;
        ALTER TABLE task_events_0487 RENAME TO task_events;
        CREATE UNIQUE INDEX uq_task_events_event_id
            ON task_events(event_id);
        CREATE UNIQUE INDEX uq_task_events_workspace_sequence
            ON task_events(workspace_id, sequence);
        CREATE INDEX ix_task_events_workspace_id
            ON task_events(workspace_id);
        CREATE INDEX ix_task_events_session_id
            ON task_events(session_id);
        CREATE INDEX ix_task_events_run_id
            ON task_events(run_id);
        CREATE INDEX ix_task_events_task_id
            ON task_events(task_id);
        CREATE INDEX ix_task_events_agent_run_id
            ON task_events(agent_run_id);
        COMMIT;
        """
    )


def downgrade(connection: sqlite3.Connection) -> None:
    if not (UP_COLUMNS & _columns(connection)):
        return
    taskless = connection.execute(
        "SELECT COUNT(*) FROM task_events WHERE task_id IS NULL"
    ).fetchone()[0]
    if taskless:
        raise RuntimeError(
            "cannot downgrade task_events while taskless 0.4.87 events exist"
        )
    connection.executescript(
        """
        BEGIN IMMEDIATE;
        CREATE TABLE task_events_legacy (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            task_id VARCHAR(32) NOT NULL,
            timestamp VARCHAR(64) NOT NULL,
            type VARCHAR(64) NOT NULL,
            role VARCHAR(64),
            agent VARCHAR(64),
            data_json TEXT DEFAULT '{}'
        );
        INSERT INTO task_events_legacy (
            id, task_id, timestamp, type, role, agent, data_json
        )
        SELECT id, task_id, timestamp, type, role, agent, data_json
        FROM task_events
        ORDER BY id;
        DROP TABLE task_events;
        ALTER TABLE task_events_legacy RENAME TO task_events;
        CREATE INDEX ix_task_events_task_id ON task_events(task_id);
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
    print(f"task_events migration {args.direction}: {args.database}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

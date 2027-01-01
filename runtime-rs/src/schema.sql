CREATE TABLE IF NOT EXISTS tasks (
    id VARCHAR(32) NOT NULL,
    prompt TEXT NOT NULL,
    project_path TEXT NOT NULL,
    task_type VARCHAR(64),
    languages_json TEXT,
    risk VARCHAR(32),
    complexity VARCHAR(32),
    requirements_json TEXT,
    acceptance_criteria_json TEXT,
    constraints_json TEXT,
    status VARCHAR(64) NOT NULL,
    plan_json TEXT,
    analysis_json TEXT,
    documentation_review_json TEXT,
    iteration INTEGER,
    last_score FLOAT,
    cancel_requested INTEGER,
    error TEXT,
    created_at DATETIME,
    updated_at DATETIME,
    PRIMARY KEY (id)
);

CREATE TABLE IF NOT EXISTS task_events (
    id INTEGER NOT NULL,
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
    data_json TEXT,
    PRIMARY KEY (id),
    CONSTRAINT uq_task_events_event_id UNIQUE (event_id),
    CONSTRAINT uq_task_events_workspace_sequence UNIQUE (workspace_id, sequence)
);
CREATE INDEX IF NOT EXISTS ix_task_events_session_id ON task_events (session_id);
CREATE INDEX IF NOT EXISTS ix_task_events_agent_run_id ON task_events (agent_run_id);
CREATE INDEX IF NOT EXISTS ix_task_events_task_id ON task_events (task_id);
CREATE INDEX IF NOT EXISTS ix_task_events_run_id ON task_events (run_id);
CREATE INDEX IF NOT EXISTS ix_task_events_workspace_id ON task_events (workspace_id);

CREATE TABLE IF NOT EXISTS task_iterations (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    iteration INTEGER NOT NULL,
    score FLOAT,
    status VARCHAR(64),
    notes_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_task_iterations_task_id ON task_iterations (task_id);

CREATE TABLE IF NOT EXISTS subtasks (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    role VARCHAR(64) NOT NULL,
    description TEXT NOT NULL,
    status VARCHAR(64),
    payload_json TEXT,
    stage VARCHAR(64),
    position INTEGER,
    depends_on INTEGER,
    attempt INTEGER,
    replaces_id INTEGER,
    started_at VARCHAR(64),
    finished_at VARCHAR(64),
    agent_run_id INTEGER,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_subtasks_task_id ON subtasks (task_id);
CREATE INDEX IF NOT EXISTS ix_subtasks_stage ON subtasks (stage);

CREATE TABLE IF NOT EXISTS agent_runs (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    role VARCHAR(64) NOT NULL,
    agent VARCHAR(64) NOT NULL,
    model VARCHAR(128),
    command_json TEXT,
    cwd TEXT,
    started_at VARCHAR(64),
    finished_at VARCHAR(64),
    exit_code INTEGER,
    timed_out INTEGER,
    stdout TEXT,
    stderr TEXT,
    status VARCHAR(64),
    changed_files_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_agent_runs_task_id ON agent_runs (task_id);

CREATE TABLE IF NOT EXISTS agent_processes (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    project_path TEXT NOT NULL,
    role VARCHAR(64),
    agent VARCHAR(64),
    pid INTEGER NOT NULL,
    image TEXT,
    create_time FLOAT,
    owner_pid INTEGER NOT NULL,
    started_at VARCHAR(64),
    finished_at VARCHAR(64),
    reaped_at VARCHAR(64),
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_agent_processes_task_id ON agent_processes (task_id);

CREATE TABLE IF NOT EXISTS routing_decisions (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    strategy VARCHAR(128),
    decision_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_routing_decisions_task_id ON routing_decisions (task_id);

CREATE TABLE IF NOT EXISTS test_runs (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    command TEXT NOT NULL,
    category VARCHAR(64) NOT NULL,
    exit_code INTEGER,
    duration_s FLOAT,
    stdout TEXT,
    stderr TEXT,
    status VARCHAR(64),
    discovery_source VARCHAR(128),
    failure_kind VARCHAR(64),
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_test_runs_task_id ON test_runs (task_id);

CREATE TABLE IF NOT EXISTS validation_rounds (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    iteration INTEGER,
    status VARCHAR(64) NOT NULL,
    score FLOAT,
    payload_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_validation_rounds_task_id ON validation_rounds (task_id);

CREATE TABLE IF NOT EXISTS validation_issues (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    issue_id VARCHAR(32) NOT NULL,
    severity VARCHAR(32) NOT NULL,
    description TEXT NOT NULL,
    resolved INTEGER,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_validation_issues_task_id ON validation_issues (task_id);

CREATE TABLE IF NOT EXISTS artifacts (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    kind VARCHAR(64) NOT NULL,
    path TEXT NOT NULL,
    meta_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_artifacts_task_id ON artifacts (task_id);

CREATE TABLE IF NOT EXISTS memories (
    id INTEGER NOT NULL,
    task_id VARCHAR(32),
    kind VARCHAR(64) NOT NULL,
    content TEXT NOT NULL,
    meta_json TEXT,
    created_at DATETIME,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_memories_task_id ON memories (task_id);

CREATE TABLE IF NOT EXISTS sessions (
    id VARCHAR(32) NOT NULL,
    workspace_id VARCHAR(64) NOT NULL,
    title TEXT,
    created_at VARCHAR(64) NOT NULL,
    updated_at VARCHAR(64) NOT NULL,
    meta_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_sessions_workspace_id ON sessions (workspace_id);

CREATE TABLE IF NOT EXISTS runs (
    id VARCHAR(32) NOT NULL,
    workspace_id TEXT NOT NULL,
    session_id VARCHAR(32),
    task_ids_json TEXT,
    status VARCHAR(64) NOT NULL,
    created_at VARCHAR(64) NOT NULL,
    started_at VARCHAR(64),
    finished_at VARCHAR(64),
    meta_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_runs_session_id ON runs (session_id);
CREATE INDEX IF NOT EXISTS ix_runs_workspace_id ON runs (workspace_id);

CREATE TABLE IF NOT EXISTS messages (
    id VARCHAR(32) NOT NULL,
    session_id VARCHAR(32) NOT NULL,
    role VARCHAR(64) NOT NULL,
    content TEXT NOT NULL,
    created_at VARCHAR(64) NOT NULL,
    meta_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_messages_session_id ON messages (session_id);

CREATE TABLE IF NOT EXISTS agent_performance (
    id INTEGER NOT NULL,
    agent VARCHAR(64) NOT NULL,
    runs INTEGER,
    successes INTEGER,
    failures INTEGER,
    avg_duration_s FLOAT,
    last_score FLOAT,
    PRIMARY KEY (id),
    UNIQUE (agent)
);

CREATE TABLE IF NOT EXISTS strategy_performance (
    id INTEGER NOT NULL,
    strategy VARCHAR(128) NOT NULL,
    runs INTEGER,
    successes INTEGER,
    failures INTEGER,
    avg_score FLOAT,
    PRIMARY KEY (id),
    UNIQUE (strategy)
);

CREATE TABLE IF NOT EXISTS documentation_updates (
    id INTEGER NOT NULL,
    task_id VARCHAR(32) NOT NULL,
    required INTEGER,
    reason TEXT,
    files_updated_json TEXT,
    files_reviewed_json TEXT,
    validation VARCHAR(64),
    payload_json TEXT,
    PRIMARY KEY (id)
);
CREATE INDEX IF NOT EXISTS ix_documentation_updates_task_id ON documentation_updates (task_id);

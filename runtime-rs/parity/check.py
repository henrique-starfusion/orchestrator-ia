"""Compara o runtime em Rust com o Python, lado a lado.

    pip install -e runtime
    python runtime-rs/parity/check.py
"""

from __future__ import annotations

import json
import random
import sqlite3
import subprocess
import tempfile
from pathlib import Path

from orchestrator_runtime.cli import _task_preview
from orchestrator_runtime.errors import InvalidTransitionError
from orchestrator_runtime.memory.database import create_session_factory
from orchestrator_runtime.tasks.models import AcceptanceCriterion, TaskRecord
from orchestrator_runtime.tasks.repository import TaskRepository
from orchestrator_runtime.tasks.state_machine import (
    TERMINAL_STATES,
    TaskState,
    assert_transition,
)
from orchestrator_runtime.textutil import repair_mojibake

CRATE = Path(__file__).resolve().parents[1]
BIN = CRATE / "target" / "debug"


def run(name: str, *args: str, stdin: str | None = None) -> str:
    done = subprocess.run(
        [str(BIN / name), *args], input=stdin, capture_output=True, encoding="utf-8"
    )
    assert done.returncode == 0, done.stderr
    return done.stdout


def same(label: str, rust: object, python: object) -> None:
    assert rust == python, f"{label}\n  rust:   {rust!r}\n  python: {python!r}"
    print(f"ok  {label}")


def allowed(a: TaskState, b: TaskState) -> bool:
    try:
        assert_transition(a, b)
        return True
    except InvalidTransitionError:
        return False


def check_states() -> None:
    python = [
        [
            a.value,
            [b.value for b in TaskState if allowed(a, b)],
            a in TERMINAL_STATES,
            a in TaskRepository.ACTIVE_STATUSES,
        ]
        for a in TaskState
    ]
    same("transições de estado", json.loads(run("examples/parity_dump", "states")), python)


def check_text() -> None:
    rng = random.Random(7)
    pieces = [
        "ação", "bem-vindo", "a-b", "co-op-era", "x--y", "fim.", "e:", "-", "--flag",
        "pré-visualização", "0-1", "https://exemplo.com/um-caminho/longo", "_a-bc", "“aspas”",
        "exigÃªncia", "NÃO", "Ã§", "\n", "\t", "palavra" * 15, "é", "a", "de", "correção;",
    ]
    samples = ["", "exigÃªncia", "SÃO", "aÃ\u0083Â§Ã\u0083Â£o"]
    samples += [
        rng.choice([" ", " ", ""]).join(rng.choices(pieces, k=rng.randint(1, 22)))
        for _ in range(20000)
    ]
    rust = json.loads(run("examples/parity_dump", "text", stdin=json.dumps(samples)))
    python = [[_task_preview(s), repair_mojibake(s)] for s in samples]
    wrong = [(s, r, p) for s, r, p in zip(samples, rust, python) if r != p]
    assert not wrong, f"{len(wrong)} textos divergem, por exemplo {wrong[:3]}"
    print(f"ok  prévia e mojibake em {len(samples)} textos")


def schema(path: Path) -> list[str]:
    rows = sqlite3.connect(path).execute(
        "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name"
    )
    return [" ".join(sql.split()) for (sql,) in rows]


def check_database(tmp: Path) -> None:
    python_db = tmp / "python.db"
    create_session_factory(str(python_db))().connection()
    rust_db = tmp / "rust.db"
    written = json.loads(run("examples/parity_dump", "write", str(rust_db)))
    same("esquema do banco", schema(rust_db), schema(python_db))

    repo = TaskRepository(str(rust_db))
    task = repo.get(written["id"])
    assert task is not None
    clock = {"created_at", "updated_at"}
    same(
        "Python lê a task gravada pelo Rust",
        {k: v for k, v in written.items() if k not in clock},
        task.model_dump(mode="json", exclude=clock),
    )
    task.id = "copia0000000"
    repo.create(task)
    columns = "acceptance_criteria_json, constraints_json, plan_json, languages_json"
    rows = sqlite3.connect(rust_db).execute(f"SELECT {columns} FROM tasks").fetchall()
    same("mesmos bytes nas colunas JSON", rows[0], rows[1])
    event = repo.list_events(written["id"])[0]
    assert event["data"]["summary"] == "RECEIVED -> ANALYZING"


def check_cli(tmp: Path) -> None:
    """Banco escrito pelo Python, lido pelos dois.

    A saída esperada vem do repositório, e não do `task list` do Python, porque
    aquele comando também varre a fila e altera tarefas.
    """
    data = tmp / "projeto" / ".orchestrator" / "data"
    data.mkdir(parents=True)
    repo = TaskRepository(str(data / "orchestrator.db"))
    for i, state in enumerate(TaskState):
        task = TaskRecord(
            prompt=f"Tarefa {i}: " + "corrigir a pré-visualização do relatório " * (i % 4),
            project_path="/projeto",
            status=state,
            last_score=[None, 1.0, 0.925][i % 3],
            plan={"n": i, "lista": [], "texto": "ç"} if i % 2 else None,
            acceptance_criteria=[
                AcceptanceCriterion(id="AC-1", description="README documenta o uso")
            ],
        )
        repo.create(task)
        repo.add_artifact(task.id, "log", f"/tmp/{i}.txt", {"i": i} if i % 2 else None)
        if task.status not in TERMINAL_STATES and allowed(task.status, TaskState.FAILED):
            repo.transition(task, TaskState.FAILED, reason="fim")

    def pretty(value: object) -> str:
        return json.dumps(value, ensure_ascii=False, indent=2, default=str) + "\n"

    def cli(*args: str) -> str:
        return run("orchestrator-runtime-rs", "task", *args, "--project", str(tmp / "projeto"))

    tasks = repo.list_tasks()
    same("task list --json", cli("list", "--json"), pretty([t.model_dump() for t in tasks]))
    same(
        "task list",
        cli("list"),
        "".join(f"{t.id}\t{t.status.value}\t{_task_preview(t.prompt)}\n" for t in tasks),
    )
    for t in tasks:
        assert cli("logs", t.id) == pretty(repo.list_events(t.id))
        assert cli("artifacts", t.id) == pretty(repo.list_artifacts(t.id))
    print(f"ok  task logs e artifacts em {len(tasks)} tasks")


def main() -> None:
    subprocess.run(["cargo", "build", "-q", "--bins", "--examples"], cwd=CRATE, check=True)
    with tempfile.TemporaryDirectory() as raw:
        check_states()
        check_text()
        check_database(Path(raw))
        check_cli(Path(raw))


if __name__ == "__main__":
    main()

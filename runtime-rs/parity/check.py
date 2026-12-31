"""Compara o runtime em Rust com o Python, lado a lado.

    pip install -e runtime
    python runtime-rs/parity/check.py
"""

from __future__ import annotations

import json
import os
import random
import re
import sqlite3
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

from orchestrator_runtime.cli import _task_preview
from orchestrator_runtime.errors import InvalidTransitionError
from orchestrator_runtime.events import EventType
from orchestrator_runtime.watch import format_event_line
from orchestrator_runtime.memory.database import create_session_factory
from orchestrator_runtime.planning.analyzer import CriteriaBuilder, TaskAnalyzer
from orchestrator_runtime.planning.chain import chain_stages
from orchestrator_runtime.planning.loops import LOOPS
from orchestrator_runtime.tasks.models import AcceptanceCriterion, TaskRecord
from orchestrator_runtime.tasks.repository import TaskRepository
from orchestrator_runtime.tasks.state_machine import (
    TERMINAL_STATES,
    TaskState,
    assert_transition,
)
from orchestrator_runtime.testing.discovery import TestRunner
from orchestrator_runtime.textutil import repair_mojibake
from orchestrator_runtime.validation.test_integrity import analyze_diff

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


def check_analysis() -> None:
    """Tipo, risco, roteiro, escopo e critérios do mesmo pedido, nos dois."""
    rng = random.Random(11)
    words = [k.rstrip("*") for loop in LOOPS.values() for k in loop.keywords]
    pieces = words + [
        "Implemente", "corrigir o erro", "corrige", "não corrigir", "se for bug,", "trata-se de",
        "auditar", "analisar", "Revisar a segurança", "security review", "arquitetura",
        "design do sistema", "documentação", "README", "changelog", "testes", "pytest", "fix",
        "sem criar função soma", "criar função soma(a, b)", "src/api/a.py", "./docs/x.md,",
        "outro/lugar", "C:/abs/x", "../fora/y", "0.4.1", "C#", "rust", " go ", "crie o módulo",
        "\n", "\n", ". ", "; ", ": ", "\nAC-001: a suite de testes passa\n",
        "\n- AC-2 (obrigatório) - gerar relatório em docs/r.md.\n", "\nAC-3: curto\n",
        "Critérios: abrir o arquivo; responder em docs/a.md; ok. Depois", "\nCritérios de aceite:\n",
        "\n- primeiro item da lista.\n2) segundo item da lista\n", "/bug", "/loop-review x",
        "palavra qualquer sem sentido algum " * 4,
    ]
    roots = [[], ["src", "docs", "package.json"], ["pyproject.toml", "src"], ["App.csproj"]]
    samples = [
        (rng.choice([" ", " ", "", "-"]).join(rng.choices(pieces, k=rng.randint(1, 9))),
         rng.choice(roots))
        for _ in range(20000)
    ]
    # Divergência proposital: o Rust trata "não funciona" como sintoma; o Python o descarta
    # como cláusula negada.
    symptom = ("não funciona", "nao funciona")
    samples = [s for s in samples if s[0].strip() and not any(x in s[0].lower() for x in symptom)]
    rust = json.loads(run("examples/parity_dump", "analysis", stdin=json.dumps(samples)))
    def rust_requirements(prompt: str) -> list[str]:
        parts = re.split(r"[\n;]|\.(?=\s|\Z)", prompt)
        return [s.strip() for s in parts if len(s.strip()) > 12][:8] or [prompt.strip()]

    repair = re.compile(r"\b(?:corrig\w*|fix)\s+(?:o\s+)?(?:testes|erro)\b", re.I)
    wrong = []
    for (prompt, entries), got in zip(samples, rust):
        with mock.patch("orchestrator_runtime.planning.analyzer.extract_requirements", rust_requirements):
            expected = TaskAnalyzer().analyze(prompt, entries)
        expected.acceptance_criteria = CriteriaBuilder().build(prompt, expected)
        expected = expected.model_dump(mode="json")
        # Também proposital: no Rust, mandar corrigir testes ou erro desempata para "bug".
        if got["loop"] == "bug" and repair.search(prompt):
            continue
        if got != expected:
            wrong.append((prompt, {k: (got[k], v) for k, v in expected.items() if got[k] != v}))
    assert not wrong, f"{len(wrong)} análises divergem, por exemplo {wrong[:3]}"
    print(f"ok  análise e critérios de {len(samples)} pedidos")


def check_integrity() -> None:
    rng = random.Random(13)
    lines = [
        "+    assert x == 1", "-    assert x == 1", "-  expect(a).toBe(1)", "+  expect(a).toBe(2)",
        "-def test_a():", "+def test_b():", "+@pytest.mark.skip", "+ it.skip('x', () => {",
        "- it('x', () => {", "+[Ignore]", "-[Fact]", " contexto", "@@ -1 +1 @@", "+nada", "-func TestX(t",
    ]
    paths = ["tests/test_a.py", "src/a.py", "web/a.spec.ts", "Api/ContaTests.cs", "contest/a.go"]

    def diff() -> str:
        out = []
        for path in rng.sample(paths, k=rng.randint(1, 3)):
            out += [f"diff --git a/{path} b/{path}", f"--- a/{path}", f"+++ b/{path}"]
            out += rng.choices(lines, k=rng.randint(0, 8))
        return "\n".join(out)

    diffs = [diff() for _ in range(3000)]
    rust = json.loads(run("examples/parity_dump", "integrity", stdin=json.dumps(diffs)))
    same(
        f"sinais de teste enfraquecido em {len(diffs)} diffs",
        [[(f["kind"], f["path"]) for f in found] for found in rust],
        [[(f.kind, f.path) for f in analyze_diff(d)] for d in diffs],
    )


def check_suites(tmp: Path) -> None:
    """Descoberta das suítes. O Python só a expõe junto da execução, então troca o executor."""

    def python(project: Path, dirs: list[str]) -> list[tuple[str, str]]:
        seen: list[tuple[str, str]] = []

        class Recorder:
            def run(self, command, cwd, **_):
                where = Path(cwd).relative_to(project).as_posix()
                seen.append((" ".join(command), "" if where == "." else where))
                return SimpleNamespace(exit_code=0, timed_out=False, stdout="", stderr="")

        with mock.patch("orchestrator_runtime.testing.discovery.which", lambda name: name):
            TestRunner(Recorder()).run_all(project, extra_dirs=dirs)
        return seen

    layouts = {
        "raiz": ["package.json", "node_modules/x/test_a.py", "Cargo.toml", "go.mod", "pom.xml"],
        "dotnet": ["B.csproj", "A.slnx", "src/x/C.csproj"],
        "subpastas": [
            "src/back/App.sln", "src/web/package.json", "src/web/node_modules/a.js",
            "a/b/c/go.mod", ".oculta/go.mod", "build/go.mod", "py/tests/unit/a.py",
        ],
        "filhos": ["api/.git/HEAD", "api/go.mod", "web/.git/HEAD", "web/build.gradle.kts"],
        "makefile": ["Makefile"],
        "vazio": [],
    }
    for name, files in layouts.items():
        project = tmp / "suites" / name
        project.mkdir(parents=True)
        for file in files:
            (project / file).parent.mkdir(parents=True, exist_ok=True)
            (project / file).write_text("test:\n" if file == "Makefile" else "{}")
        changed = ["api/main.go", "solto.txt"] if name == "filhos" else []
        rust = json.loads(run("examples/parity_dump", "suites", str(project), *changed))
        got = [(" ".join(s["command"]), s["dir"]) for s in rust]
        got = [(c.replace("python -m pytest", "pytest"), d) for c, d in got]
        same(f"suítes em '{name}'", got, python(project, ["api"] if changed else []))


def host_text(content: str) -> dict:
    return {"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": content}]}


def host_run(project: Path, prompt: str, replies: list[dict | int | None], *, expected_exit: int = 0) -> dict:
    """Executa o binário contra um ai-host local com respostas roteirizadas."""
    class Host(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            self.rfile.read(int(self.headers["Content-Length"]))
            if not replies:
                self.send_error(400, "roteiro de respostas esgotado")
                return
            reply = replies.pop(0)
            if reply is None:
                db_path = project / ".orchestrator/data/orchestrator.db"
                with sqlite3.connect(db_path) as db:
                    task_id, = db.execute("SELECT id FROM tasks").fetchone()
                run("orchestrator-runtime-rs", "cancel", task_id, "--project", str(project))
            if isinstance(reply, int):
                self.send_error(reply)
                return
            body = json.dumps({"status": "completed", "output": [reply or host_text("")]}).encode()
            try:
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                if reply is not None:
                    raise

        def log_message(self, *_: object) -> None:
            pass

    (project / ".orchestrator").mkdir(parents=True)
    (project / "README.md").write_text("# x\n", encoding="utf-8")
    host = "localhost"
    with HTTPServer((host, 0), Host) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            env = {
                "ORCHESTRATOR_AI_HOST_URL": f"http://{host}:{server.server_port}/v1",
                "ORCHESTRATOR_AI_HOST_TOKEN": "".join(chr(c) for c in range(65, 97)),
            }
            result = subprocess.run(
                [str(BIN / "orchestrator-runtime-rs"), "run", "--json", "--project",
                 str(project), "--prompt", prompt],
                capture_output=True, encoding="utf-8", env=os.environ | env, timeout=90,
            )
            assert result.returncode == expected_exit, (result.stdout, result.stderr)
            assert not replies, f"respostas não consumidas: {replies!r}"
            return json.loads(result.stdout)
        finally:
            server.shutdown()
            worker.join()


def check_run(tmp: Path) -> None:
    """O binário de ponta a ponta, e o Python lendo a tarefa que ele deixou."""
    write = {"type": "function_call", "call_id": "c1", "name": "write_file",
             "arguments": json.dumps({"path": "valor.txt", "content": "1"})}
    report = {"status": "done", "summary": "gravei", "remaining": [], "question": "", "options": []}
    verdict = {"approved": True, "score": 0.95, "blocking_issues": [],
               "non_blocking_issues": [], "summary": "ok"}
    project = tmp / "fluxo"
    written = host_run(project, "Implemente valor.txt", [
        host_text("plano"), write, host_text(json.dumps(report)), host_text(json.dumps(verdict)),
    ])
    repo = TaskRepository(str(project / ".orchestrator/data/orchestrator.db"))
    task = repo.get(written["task"]["id"])
    assert task is not None
    clock = {"created_at", "updated_at"}
    same(
        "Python lê a tarefa executada pelo Rust",
        {k: v for k, v in written["task"].items() if k not in clock},
        task.model_dump(mode="json", exclude=clock),
    )
    assert task.status is TaskState.COMPLETED and written["changed_files"] == ["valor.txt"]
    last = repo.last_validation_round(task.id)
    assert last is not None and (last["status"], last["score"]) == ("approved", 0.95), last
    assert repo.changed_files_reported(task.id) == ["valor.txt"]
    assert {m["kind"] for m in repo.search_memories("valor.txt")} == {"episode", "learning"}
    known = {e.value for e in EventType}
    assert {e["type"] for e in repo.list_events(task.id)} <= known
    lines = [format_event_line(e) for e in repo.list_events(task.id)]
    assert any("esperando a resposta do modelo" in line for line in lines), lines
    print("ok  validação, arquivos, memória e eventos dessa tarefa")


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


def check_chain(tmp: Path) -> None:
    """Tarefa do Python, com a cadeia de estágios aberta, encerrada pelos dois."""
    data = tmp / "cadeia" / ".orchestrator" / "data"
    data.mkdir(parents=True)
    repo = TaskRepository(str(data / "orchestrator.db"))

    def ended(cancel) -> tuple[list, list, list, dict]:
        task = TaskRecord(prompt="Corrigir o erro", project_path=str(tmp / "Cadeia"))
        repo.create(task)
        repo.transition(task, TaskState.ANALYZING, reason="x")
        repo.create_chain(task.id, [s.as_row() for s in chain_stages(LOOPS["bug"])], loop="bug")
        for state in ("ANALYZING", "RETRIEVING_MEMORY", "PLANNING"):
            if state != "ANALYZING":
                repo.transition(task, TaskState(state), reason="x")
            repo.advance_chain(task.id, TaskState(state))
        seen = len(repo.list_events(task.id))
        cancel(task)
        events = repo.list_events(task.id)[seen:]
        assert [e["sequence"] for e in events] == sorted(e["sequence"] for e in events)
        first = repo.list_chain(task.id)[0]["id"]
        chain = [
            (s["stage"], s["status"], s["payload"].get("error"), bool(s["finished_at"]))
            for s in repo.list_chain(task.id)
        ]
        with sqlite3.connect(data / "orchestrator.db") as db:
            runs = db.execute(
                "SELECT role, status, stderr, finished_at IS NULL FROM agent_runs "
                "WHERE task_id = ? ORDER BY id", (task.id,)
            ).fetchall()
        assert len(runs) == 2
        told = [
            (e["type"], e["role"], e["workspace_id"], e["run_id"] == task.id,
             e["data"].get("stage"), e["data"].get("status"), e["data"].get("summary"),
             e["data"].get("subtask_id", first) - first, bool(e["agent_run_id"]))
            for e in events if e["type"].startswith("subtask_")
        ]
        run = repo.get_run(task.id).model_dump()
        return chain, runs, told, {k: run[k] for k in ("workspace_id", "status")} | {
            "fim": bool(run["finished_at"]), "inicio": bool(run["started_at"])
        }

    def by_python(task: TaskRecord) -> None:
        repo.transition(task, TaskState.CANCELLED, reason="x")

    def by_rust(task: TaskRecord) -> None:
        run("orchestrator-runtime-rs", "cancel", task.id, "--project", str(tmp / "cadeia"))

    same("cancelar uma tarefa com estágios abertos", ended(by_rust), ended(by_python))


def chain_snapshot(repo: TaskRepository, db_path: Path, task_id: str) -> tuple:
    chain = repo.list_chain(task_id)
    assert chain, "o runtime não criou a cadeia"
    row_ids = {row["id"]: i for i, row in enumerate(chain, 1)}
    with sqlite3.connect(db_path) as db:
        db.row_factory = sqlite3.Row
        runs = [dict(row) for row in db.execute(
            "SELECT * FROM agent_runs WHERE task_id = ? ORDER BY id", (task_id,)
        )]
    run_ids = {row["id"]: i for i, row in enumerate(runs, 1)}
    linked = [row["agent_run_id"] for row in chain if row["agent_run_id"] is not None]
    assert len(linked) == len(set(linked)) and set(linked) == set(run_ids)
    assert all(row["status"] not in {"PENDING", "READY", "RUNNING"} for row in chain)
    for row in chain:
        assert row.pop("task_id") == task_id
        row["id"] = row_ids[row["id"]]
        for key in ("depends_on", "replaces_id"):
            if row[key] is not None:
                row[key] = row_ids[row[key]]
        if row["agent_run_id"] is not None:
            row["agent_run_id"] = run_ids[row["agent_run_id"]]
        for key in ("started_at", "finished_at"):
            row[key] = bool(row[key])
    for row in runs:
        assert row.pop("task_id") == task_id
        row["id"] = run_ids[row["id"]]
        for key in ("started_at", "finished_at"):
            row[key] = bool(row[key])
        row["command_json"] = json.loads(row["command_json"])
        if row["changed_files_json"] is not None:
            row["changed_files_json"] = json.loads(row["changed_files_json"])
        if row["cwd"]:
            row["cwd"] = Path(row["cwd"]).resolve() == db_path.parents[2].resolve()
    events = []
    for event in repo.list_events(task_id):
        if event["type"] == "state_changed":
            events.append((event["type"], event["data"]["to"]))
        elif event["type"].startswith("subtask_"):
            assert event["task_id"] == event["run_id"] == task_id
            assert event["workspace_id"]
            data = dict(event["data"])
            data["subtask_id"] = row_ids[data["subtask_id"]]
            if data["depends_on"] is not None:
                data["depends_on"] = row_ids[data["depends_on"]]
            linked_run = event["agent_run_id"]
            events.append((event["type"], event["role"], event["agent"],
                           None if linked_run is None else run_ids[int(linked_run)], data))
    return chain, runs, events


def check_created_chains(tmp: Path) -> None:
    """O Rust roda o fluxo; o repositório Python recebe os mesmos estímulos."""
    report = json.dumps({"status": "done", "summary": "gravei", "remaining": [],
                         "question": "", "options": []})

    def verdict(approved: bool) -> str:
        return json.dumps({"approved": approved, "score": 0.95 if approved else 0.4,
                           "blocking_issues": [] if approved else ["ajuste o valor"],
                           "non_blocking_issues": [], "summary": "conferi"})

    def write(value: str) -> dict:
        return {"type": "function_call", "call_id": f"write-{value}", "name": "write_file",
                "arguments": json.dumps({"path": "valor.txt", "content": value})}

    for loop_id in (None, "bug"):
        prompt = ("/loop-bug " if loop_id else "") + "Grave o valor em valor.txt"
        for case in ("completed", "corrected", "cancelled", "failed"):
            rust_project = tmp / f"rust-chain-{loop_id}-{case}"
            replies = [host_text("plano")]
            if case == "cancelled":
                replies.append(None)
            elif case == "failed":
                replies.append(401)
            else:
                replies += [write("1"), host_text(report), host_text(verdict(case != "corrected"))]
                if case == "corrected":
                    replies += [write("2"), host_text(report), host_text(verdict(True))]
            terminal = {"cancelled": TaskState.CANCELLED, "failed": TaskState.FAILED}.get(
                case, TaskState.COMPLETED
            )
            written = host_run(rust_project, prompt, replies,
                               expected_exit=int(terminal != TaskState.COMPLETED))
            rust_task = written["task"]
            assert rust_task["status"] == terminal.value, written
            rust_db = rust_project / ".orchestrator/data/orchestrator.db"
            rust_repo = TaskRepository(str(rust_db))
            rust = chain_snapshot(rust_repo, rust_db, rust_task["id"])

            python_project = tmp / f"python-chain-{loop_id}-{case}"
            python_db = python_project / ".orchestrator/data/orchestrator.db"
            python_db.parent.mkdir(parents=True)
            repo = TaskRepository(str(python_db))
            task = TaskRecord(prompt=prompt, project_path=str(python_project))
            repo.create(task)

            def move(state: TaskState) -> None:
                repo.transition(task, state, reason="paridade")

            def agent(role: str, output: str | None, *, failed: bool = False) -> None:
                provider = "claude" if role in {"planner", "validator"} else "codex"
                runs = repo.begin_agent_runs(task.id, role=role, agent=provider,
                                             model=f"{provider}/default", command_json="[]",
                                             cwd=str(python_project), started_at=task.updated_at)
                assert runs
                if output is not None:
                    for run_id in runs:
                        repo.finish_agent_run(
                            run_id, finished_at=task.updated_at, exit_code=int(failed),
                            timed_out=False, stdout=output, stderr=rust_task["error"] if failed else "",
                            status="failed" if failed else "completed",
                            changed_files_json=json.dumps(["valor.txt"] if role in {"executor", "corrector"}
                                                          and not failed else []),
                        )

            move(TaskState.ANALYZING)
            repo.create_chain(task.id, [s.as_row() for s in chain_stages(LOOPS.get(loop_id))], loop=loop_id)
            repo.advance_chain(task.id, task.status)
            move(TaskState.RETRIEVING_MEMORY)
            move(TaskState.PLANNING)
            move(TaskState.SELECTING_AGENTS)
            agent("planner", "plano")
            move(TaskState.EXECUTING)
            if case == "cancelled":
                agent("executor", None)
            elif case == "failed":
                agent("executor", "", failed=True)
            else:
                agent("executor", report)
                move(TaskState.TESTING)
                move(TaskState.VALIDATING)
                agent("validator", verdict(case != "corrected"))
                if case == "corrected":
                    move(TaskState.CORRECTING)
                    move(TaskState.EXECUTING)
                    agent("corrector", report)
                    move(TaskState.TESTING)
                    move(TaskState.VALIDATING)
                    agent("validator", verdict(True))
                move(TaskState.UPDATING_DOCUMENTATION)
                move(TaskState.CONSOLIDATING)
            move(terminal)
            python = chain_snapshot(repo, python_db, task.id)
            for field, actual, expected in zip(("cadeia", "agent_runs", "eventos"), rust, python):
                same(f"{field}: {case}, roteiro={loop_id}", actual, expected)


def check_queue(tmp: Path) -> None:
    from orchestrator_runtime.tasks.service import TaskService

    db = tmp / "queue.db"
    project = str(tmp)
    front, *ids = json.loads(run("examples/parity_dump", "queue", str(db), project))
    repo = TaskRepository(str(db))
    same("Python lê a fila FIFO gravada pelo Rust", [t.id for t in repo.list_queued(project)], ids)
    known = {e.value for e in EventType}
    for position, task_id in enumerate(ids, start=1):
        task = repo.get(task_id)
        assert task is not None and task.status is TaskState.QUEUED
        assert TaskService._blocked_by_from_error(task.error) == front
        events = repo.list_events(task_id)
        assert {e["type"] for e in events} <= known
        queued, = [e["data"] for e in events if e["type"] == "task_queued"]
        assert queued == {
            "to": "QUEUED", "summary": f"QUEUED behind {front} pos={position}",
            "blocked_by": front, "queue_position": position, "reason": "workspace_busy",
            "wait_reason": "undeclared_scope",
        }


def check_learning(tmp: Path) -> None:
    from orchestrator_runtime.memory import learnings

    rust_root = tmp / "learning-rust"
    python_root = tmp / "learning-python"
    db = tmp / "learning-parity.db"
    repo = TaskRepository(str(db))
    for i, (score, limit) in enumerate([(None, 1500), (1.0, 340)]):
        status = TaskState.INCOMPLETE if score is None else TaskState.COMPLETED
        task = SimpleNamespace(
            id=f"parity-{i}", prompt=f"Catálogo{['primeiro', 'segundo'][i]} " + "ação " * 70,
            status=status, last_score=score, task_type="implementation",
            analysis={"selected_skills": ["catálogo"]},
            plan={"roles": {"executor": "codex/default"}}, documentation_review=None,
        )
        learning = learnings.extract_learning(
            task, success=score is not None, strategy="parity",
            run_ctx={
                "changed_files": [f"src/ação{n}.rs" for n in range(23)],
                "test_results": [{"command": f"suíte {n}", "status": "failed"} for n in range(8)],
                "last_validation": {"blocking_issues": [
                    {"id": f"AC-{n}", "description": "Ordenação pendente"} for n in range(7)
                ]},
            },
        )
        digest = learnings.build_digest(learning, max_chars=limit)
        markdown = learnings.render_markdown(learning, digest)
        content = learnings.memory_content(learning)
        rust = json.loads(run("examples/parity_dump", "learning", str(rust_root), stdin=json.dumps([learning, limit])))
        same(f"formato do aprendizado {i}", rust, {
            "learning": learning, "digest": digest, "markdown": markdown, "content": content,
        })
        same(f"Markdown exportado {i}", (rust_root / learnings.learning_rel_path(task.id)).read_text(encoding="utf-8"), markdown)
        learnings.update_index(python_root, learning, digest)
        repo.save_memory("learning", content, task_id=task.id, meta={**learning, "session_digest": digest})
        query = task.prompt.split()[0]
        same(f"Rust lê SQLite gravado pelo Python {i}", json.loads(run("examples/parity_dump", "read-learning", str(db), query)), [digest])
    same("índice de aprendizados", json.loads((rust_root / ".orchestrator/memory/index.json").read_text(encoding="utf-8")),
         json.loads((python_root / "index.json").read_text(encoding="utf-8")))


def main() -> None:
    subprocess.run(["cargo", "build", "-q", "--bins", "--examples"], cwd=CRATE, check=True)
    # No Windows o SQLite do Python ainda segura o banco na hora de apagar a pasta.
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as raw:
        check_states()
        check_text()
        check_analysis()
        check_integrity()
        check_suites(Path(raw))
        check_database(Path(raw))
        check_learning(Path(raw))
        check_queue(Path(raw))
        check_cli(Path(raw))
        check_run(Path(raw))
        check_chain(Path(raw))
        check_created_chains(Path(raw))


if __name__ == "__main__":
    main()

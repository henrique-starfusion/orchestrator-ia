"""Issue #18 (F3b): cada estágio do laço é uma subtarefa encadeada.

O DEFEITO que originou a issue: até a 0.4.87 o estágio era só um ESTADO da
única linha da task em `tasks`. A tabela `subtasks` existia desde o primeiro
schema com ZERO linhas de cadeia, então quem olhava o painel via uma linha
trocando de rótulo — sem saber qual estágio já fechou, qual está executando,
qual falhou e quantas vezes foi tentado.
"""

from __future__ import annotations

import asyncio
import json
import sqlite3
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

import pytest
from typer.testing import CliRunner

from orchestrator_runtime.agents.base import AgentResult
from orchestrator_runtime.agents.base_adapters import FakeAgentAdapter
from orchestrator_runtime.cli import app
from orchestrator_runtime.config import load_config
from orchestrator_runtime.errors import InvalidTransitionError, SubtaskChainError
from orchestrator_runtime.events import EventType
from orchestrator_runtime.planning.chain import STAGE_ORDER, chain_stages
from orchestrator_runtime.planning.loops import LOOPS, detect_loop, get_loop
from orchestrator_runtime.tasks.models import TaskRecord
from orchestrator_runtime.tasks.repository import TaskRepository
from orchestrator_runtime.tasks.service import TaskService
from orchestrator_runtime.tasks.state_machine import (
    STAGE_BY_TASK_STATE,
    SubtaskState,
    TaskState,
    assert_subtask_transition,
)


ROOT = Path(__file__).resolve().parents[3]
MIGRATION = ROOT / "package" / "migrations" / "subtask_chain_0488.py"


def _repo(tmp_path: Path) -> TaskRepository:
    return TaskRepository(str(tmp_path / "orchestrator.db"))


def _task(repo: TaskRepository, tmp_path: Path, prompt: str = "corrigir o bug") -> TaskRecord:
    return repo.create(TaskRecord(prompt=prompt, project_path=str(tmp_path)))


def _chain(repo: TaskRepository, task: TaskRecord, loop_id: str | None = "bug") -> list[dict]:
    stages = [spec.as_row() for spec in chain_stages(get_loop(loop_id))]
    return repo.create_chain(task.id, stages, loop=loop_id)


def _por_estagio(rows: list[dict]) -> dict[str, list[dict]]:
    saida: dict[str, list[dict]] = {}
    for row in rows:
        saida.setdefault(str(row["stage"]), []).append(row)
    return saida


# --------------------------------------------------- máquina de estados


def test_subtarefa_nao_herda_os_17_estados_da_task() -> None:
    assert [estado.value for estado in SubtaskState] == [
        "PENDING",
        "READY",
        "RUNNING",
        "DONE",
        "FAILED",
        "CANCELLED",
        "SKIPPED",
    ]


@pytest.mark.parametrize(
    ("origem", "destino"),
    [
        (SubtaskState.PENDING, SubtaskState.READY),
        (SubtaskState.PENDING, SubtaskState.SKIPPED),
        (SubtaskState.READY, SubtaskState.RUNNING),
        (SubtaskState.RUNNING, SubtaskState.DONE),
        (SubtaskState.RUNNING, SubtaskState.FAILED),
        (SubtaskState.RUNNING, SubtaskState.CANCELLED),
    ],
)
def test_transicoes_permitidas(origem: SubtaskState, destino: SubtaskState) -> None:
    assert_subtask_transition(origem, destino)


@pytest.mark.parametrize(
    ("origem", "destino"),
    [
        (SubtaskState.PENDING, SubtaskState.RUNNING),  # sem passar por READY
        (SubtaskState.FAILED, SubtaskState.RUNNING),  # retentativa NÃO reabre
        (SubtaskState.DONE, SubtaskState.RUNNING),
        (SubtaskState.SKIPPED, SubtaskState.READY),
    ],
)
def test_transicoes_proibidas(origem: SubtaskState, destino: SubtaskState) -> None:
    with pytest.raises(InvalidTransitionError):
        assert_subtask_transition(origem, destino)


# --------------------------------------------------- cadeia a partir do laço


def _estagios_em_ordem(rows: list[dict]) -> list[str]:
    """Estágios da cadeia, sem repetir as irmãs de um mesmo estágio."""
    saida: list[str] = []
    for row in rows:
        if not saida or saida[-1] != row["stage"]:
            saida.append(str(row["stage"]))
    return saida


def test_cadeia_nasce_do_laco_escolhido_por_detect_loop(tmp_path: Path) -> None:
    prompt = "/loop-bug corrigir o defeito com teste que falha antes"
    loop_id = detect_loop(prompt)
    assert loop_id == "bug"

    repo = _repo(tmp_path)
    task = _task(repo, tmp_path, prompt)
    cadeia = _chain(repo, task, loop_id)
    laco = get_loop("bug")
    assert laco is not None

    assert _estagios_em_ordem(cadeia) == list(STAGE_ORDER)
    assert [row["position"] for row in cadeia] == list(
        range(1, len(STAGE_ORDER) + len(laco.stages))
    )
    assert [row["status"] for row in cadeia] == [SubtaskState.PENDING.value] * len(
        cadeia
    )
    # DEFEITO VAL-001: as etapas declaradas pelo laço têm que virar subtarefa,
    # não ficar num campo do payload de um "Executar a implementação" genérico.
    etapas = [row for row in cadeia if row["stage"] == "execute"]
    assert len(etapas) == len(laco.stages)
    assert [row["payload"]["loop_step"] for row in etapas] == list(
        range(1, len(laco.stages) + 1)
    )
    assert [row["payload"]["loop_step_text"] for row in etapas] == list(laco.stages)
    assert all(texto in row["description"] for row, texto in zip(etapas, laco.stages))
    assert all(row["payload"]["loop"] == "bug" for row in cadeia)

    # encadeamento por ESTÁGIO: irmãs do mesmo estágio dependem da última linha
    # do estágio anterior, nunca uma da outra (senão a 2ª nunca ficaria READY)
    assert cadeia[0]["depends_on"] is None
    por_id = {row["id"]: row for row in cadeia}
    for row in cadeia[1:]:
        dependencia = por_id[row["depends_on"]]
        assert dependencia["stage"] != row["stage"]
        assert dependencia["position"] < row["position"]
    assert len({row["depends_on"] for row in etapas}) == 1


def test_cadeia_sem_laco_usa_o_roteiro_padrao(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path, "tarefa qualquer sem palavra-chave de laço")
    cadeia = _chain(repo, task, None)
    assert [row["stage"] for row in cadeia] == list(STAGE_ORDER)
    assert all(row["payload"].get("loop") is None for row in cadeia)
    assert all("loop_step" not in row["payload"] for row in cadeia)


def test_cada_laco_instalado_gera_a_propria_cadeia() -> None:
    """A cadeia é do laço: roteiro diferente, cadeia diferente."""
    for loop_id, laco in LOOPS.items():
        stages = chain_stages(laco)
        etapas = [spec for spec in stages if spec.stage == "execute"]
        assert [spec.payload["loop_step_text"] for spec in etapas] == list(
            laco.stages
        ), loop_id
        assert len(stages) == len(STAGE_ORDER) - 1 + len(laco.stages), loop_id


def test_criar_cadeia_e_idempotente(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    primeira = _chain(repo, task)
    segunda = _chain(repo, task)
    assert [row["id"] for row in primeira] == [row["id"] for row in segunda]
    assert len(repo.list_chain(task.id)) == len(primeira)


def test_fanout_nao_entra_na_cadeia(tmp_path: Path) -> None:
    """Decomposição HORIZONTAL (por arquivo) não é estágio do laço."""
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    cadeia = _chain(repo, task)
    repo.add_subtask(task.id, role="executor", description="API", status="merged")
    assert len(repo.list_chain(task.id)) == len(cadeia)
    assert len(repo.list_subtasks(task.id)) == len(cadeia) + 1


# --------------------------------------------------- READY exige DONE


def test_ready_so_acontece_com_a_anterior_em_done(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)

    repo.transition(task, TaskState.ANALYZING, reason="start")
    analise = _por_estagio(repo.list_chain(task.id))["analyze"][0]
    assert analise["status"] == SubtaskState.RUNNING.value
    assert analise["started_at"]

    repo.transition(task, TaskState.RETRIEVING_MEMORY, reason="memory")
    planejar = _por_estagio(repo.list_chain(task.id))["plan"][0]
    assert planejar["status"] == SubtaskState.PENDING.value, (
        "RETRIEVING_MEMORY ainda é o estágio analisar — não pode abrir o próximo"
    )

    repo.transition(task, TaskState.PLANNING, reason="planning")
    estagios = _por_estagio(repo.list_chain(task.id))
    assert estagios["analyze"][0]["status"] == SubtaskState.DONE.value
    assert estagios["analyze"][0]["finished_at"]
    assert estagios["plan"][0]["status"] == SubtaskState.RUNNING.value


def test_ready_e_recusado_quando_a_anterior_nao_esta_done(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    repo.transition(task, TaskState.ANALYZING, reason="start")
    repo.fail_running_subtask(task.id, error="analisador morreu")

    with pytest.raises(SubtaskChainError) as erro:
        repo.advance_chain(task.id, TaskState.PLANNING)
    assert "não DONE" in str(erro.value)
    assert _por_estagio(repo.list_chain(task.id))["plan"][0]["status"] == (
        SubtaskState.PENDING.value
    )


# --------------------------------------------------- um AgentRun por subtarefa


def _agent_run(repo: TaskRepository, task_id: str, role: str) -> int:
    return repo.add_agent_run(
        task_id=task_id,
        role=role,
        agent="claude",
        status="completed",
        started_at=datetime.now(timezone.utc).isoformat(),
    )


def test_running_referencia_exatamente_um_agent_run(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    cadeia = _chain(repo, task)
    repo.transition(task, TaskState.ANALYZING, reason="start")

    em_execucao = repo.running_subtasks(task.id)
    ids = [row["agent_run_id"] for row in em_execucao]
    assert em_execucao and all(run_id is not None for run_id in ids)
    assert len(ids) == len(set(ids)), (
        "cada subtarefa RUNNING referencia seu PRÓPRIO AgentRun"
    )
    assert len(repo.list_chain(task.id)) == len(cadeia)


def test_segundo_agent_run_no_mesmo_estagio_abre_subtarefa_nova(
    tmp_path: Path,
) -> None:
    """Fallback de modelo/validator é nova tentativa, não dois runs numa linha."""
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    repo.transition(task, TaskState.ANALYZING, reason="start")

    primeiro = _agent_run(repo, task.id, "analyzer")
    segundo = _agent_run(repo, task.id, "analyzer")
    repo.attach_agent_run(task.id, primeiro)
    repo.attach_agent_run(task.id, segundo)

    tentativas = _por_estagio(repo.list_chain(task.id))["analyze"]
    assert [row["status"] for row in tentativas] == [
        SubtaskState.FAILED.value,
        SubtaskState.RUNNING.value,
    ]
    assert [row["agent_run_id"] for row in tentativas] == [primeiro, segundo]
    assert [row["attempt"] for row in tentativas] == [1, 2]
    assert tentativas[1]["replaces_id"] == tentativas[0]["id"]


def test_irmas_paralelas_do_execute_tem_agent_runs_distintos(
    tmp_path: Path,
) -> None:
    """Paralelismo por escopo continua; compartilhamento de AgentRun não."""
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    for estado, motivo in (
        (TaskState.ANALYZING, "start"),
        (TaskState.RETRIEVING_MEMORY, "memory"),
        (TaskState.PLANNING, "planning"),
        (TaskState.SELECTING_AGENTS, "agents"),
        (TaskState.EXECUTING, "execute"),
    ):
        repo.transition(task, estado, reason=motivo)

    etapas = repo.running_subtasks(task.id)
    laco = get_loop("bug")
    assert laco is not None
    assert len(etapas) == len(laco.stages) > 1
    ids = [row["agent_run_id"] for row in etapas]
    assert all(run_id is not None for run_id in ids)
    assert len(ids) == len(set(ids)) == len(laco.stages)


def test_agent_run_nasce_antes_do_agente_rodar(project: Path) -> None:
    """DEFEITO VAL-002: RUNNING ficava sem AgentRun enquanto o agente rodava.

    A linha de `agent_runs` só nascia DEPOIS do agente terminar, então o painel
    mostrava o estágio em execução apontando para lugar nenhum. Aqui o adaptador
    fake tira a foto da cadeia NO MEIO da execução.
    """
    service = _service(project)
    task = service.create_task("Crie um modulo Python com funcao soma", max_iterations=1)

    fotos: list[list[dict]] = []

    class _EspiaAdapter(FakeAgentAdapter):
        async def continue_session(self, session, request):  # type: ignore[no-untyped-def]
            if request.role in {"executor", "validator", "planner"}:
                fotos.append(service.repo.running_subtasks(task.id))
            return await super().continue_session(session, request)

    for name in ("claude", "codex", "opencode"):
        service.registry._adapters[name] = _EspiaAdapter(name, project)

    asyncio.run(service.run_task(task.id))

    assert fotos, "nenhum agente rodou — o espião não observou nada"
    com_estagio = [foto for foto in fotos if foto]
    assert com_estagio, "nenhuma subtarefa estava RUNNING durante os agentes"
    for foto in com_estagio:
        ids = [row["agent_run_id"] for row in foto]
        assert all(run_id is not None for run_id in ids), (
            "estágio RUNNING sem AgentRun enquanto o agente executava: "
            f"{[(r['stage'], r['agent_run_id']) for r in foto]}"
        )
        assert len(ids) == len(set(ids)), f"AgentRun compartilhado: {ids}"


def test_todo_estagio_running_tem_agent_run_sem_excecao(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    percurso = (
        TaskState.ANALYZING,
        TaskState.RETRIEVING_MEMORY,
        TaskState.PLANNING,
        TaskState.SELECTING_AGENTS,
        TaskState.EXECUTING,
        TaskState.TESTING,
        TaskState.VALIDATING,
        TaskState.UPDATING_DOCUMENTATION,
    )

    visitados: set[str] = set()
    internos = {
        "analyze": "orchestrator_runtime.planning.analyzer",
        "test": "orchestrator_runtime.testing.runner",
        "document": "orchestrator_runtime.documentation.updater",
    }
    for estado in percurso:
        repo.transition(task, estado, reason=f"entrar em {estado.value}")
        stage = STAGE_BY_TASK_STATE.get(estado)
        if stage is None or stage in visitados:
            continue
        visitados.add(stage)
        running = repo.running_subtasks(task.id)
        assert running and {row["stage"] for row in running} == {stage}
        ids = [row["agent_run_id"] for row in running]
        assert all(run_id is not None for run_id in ids), stage
        assert len(ids) == len(set(ids)), (
            f"duas subtarefas RUNNING de {stage} compartilham AgentRun: {ids}"
        )
        if stage in internos:
            with sqlite3.connect(tmp_path / "orchestrator.db") as connection:
                agent, command_json = connection.execute(
                    "SELECT agent, command_json FROM agent_runs WHERE id = ?",
                    (ids[0],),
                ).fetchone()
            assert agent == "runtime"
            assert internos[stage] in json.loads(command_json)

    assert visitados == set(STAGE_ORDER)


# --------------------------------------------------- retentativa


def test_retentativa_cria_subtarefa_nova_preservando_a_que_falhou(
    tmp_path: Path,
) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    repo.transition(task, TaskState.ANALYZING, reason="start")
    repo.transition(task, TaskState.RETRIEVING_MEMORY, reason="memory")
    repo.transition(task, TaskState.PLANNING, reason="planning")
    repo.transition(task, TaskState.SELECTING_AGENTS, reason="agents")
    repo.transition(task, TaskState.EXECUTING, reason="execute iter=1")

    laco = get_loop("bug")
    assert laco is not None
    passos = len(laco.stages)

    repo.fail_running_subtask(task.id, error="EXEC-SPAWN: CLI não iniciou")
    falhou = _por_estagio(repo.list_chain(task.id))["execute"]
    assert len(falhou) == passos
    assert all(row["status"] == SubtaskState.FAILED.value for row in falhou)
    assert all(row["payload"]["error"].startswith("EXEC-SPAWN") for row in falhou)

    repo.transition(task, TaskState.CORRECTING, reason="correct")
    repo.transition(task, TaskState.EXECUTING, reason="execute iter=2")

    tentativas = _por_estagio(repo.list_chain(task.id))["execute"]
    assert len(tentativas) == 2 * passos, "retentativa tem que criar subtarefa NOVA"
    primeira = [row for row in tentativas if row["attempt"] == 1]
    segunda = [row for row in tentativas if row["attempt"] == 2]
    assert [row["id"] for row in primeira] == [row["id"] for row in falhou]
    assert all(row["status"] == SubtaskState.FAILED.value for row in primeira), (
        "o histórico da que falhou não pode ser reescrito"
    )
    assert all(row["payload"]["error"].startswith("EXEC-SPAWN") for row in primeira)
    assert all(row["status"] == SubtaskState.RUNNING.value for row in segunda)
    assert [row["replaces_id"] for row in segunda] == [row["id"] for row in primeira]
    # o roteiro do laço sobrevive à retentativa, etapa por etapa
    assert [row["payload"]["loop_step_text"] for row in segunda] == list(laco.stages)
    # a nova tentativa continua encadeada ao estágio anterior, ainda em DONE
    plano = _por_estagio(repo.list_chain(task.id))["plan"][0]
    assert {row["depends_on"] for row in segunda} == {plano["id"]}
    assert plano["status"] == SubtaskState.DONE.value


# --------------------------------------------------- invariante do terminal


def test_task_nao_chega_a_terminal_com_subtarefa_running(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    repo.transition(task, TaskState.ANALYZING, reason="start")
    assert repo.running_subtasks(task.id)

    repo.transition(task, TaskState.FAILED, reason="unhandled error")

    assert repo.running_subtasks(task.id) == []
    estagios = _por_estagio(repo.list_chain(task.id))
    assert estagios["analyze"][0]["status"] == SubtaskState.FAILED.value
    assert estagios["document"][0]["status"] == SubtaskState.CANCELLED.value


def test_cancel_fecha_a_cadeia_como_cancelada(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    repo.transition(task, TaskState.ANALYZING, reason="start")
    repo.transition(task, TaskState.CANCELLED, reason="cancel requested")

    assert repo.running_subtasks(task.id) == []
    assert {row["status"] for row in repo.list_chain(task.id)} == {
        SubtaskState.CANCELLED.value
    }


def test_estagio_nao_alcancado_por_task_completa_fica_skipped(
    tmp_path: Path,
) -> None:
    """Premissa incorreta encerra em EXECUTING: o resto não é falha, é n/a."""
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    for estado, motivo in (
        (TaskState.ANALYZING, "start"),
        (TaskState.RETRIEVING_MEMORY, "memory"),
        (TaskState.PLANNING, "planning"),
        (TaskState.SELECTING_AGENTS, "agents"),
        (TaskState.EXECUTING, "execute"),
        (TaskState.COMPLETED, "premise_mismatch"),
    ):
        repo.transition(task, estado, reason=motivo)

    estagios = _por_estagio(repo.list_chain(task.id))
    assert all(
        row["status"] == SubtaskState.DONE.value for row in estagios["execute"]
    )
    assert [estagios[stage][0]["status"] for stage in ("test", "validate", "document")] == (
        [SubtaskState.SKIPPED.value] * 3
    )


def test_terminal_nao_grava_se_a_cadeia_nao_fechar(tmp_path: Path) -> None:
    """DEFEITO VAL-003: o terminal era gravado ANTES de fechar a cadeia.

    Se o fechamento falhava, a task ficava terminal com subtarefa RUNNING — a
    invariante já violada e sem ninguém para desfazer. O fechamento tem que ser
    a CONDIÇÃO da transição, não um efeito colateral depois dela.
    """
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    repo.transition(task, TaskState.ANALYZING, reason="start")
    assert repo.running_subtasks(task.id)

    def _explode(*args: object, **kwargs: object) -> None:
        raise SubtaskChainError("falha simulada ao fechar a cadeia")

    original = repo.close_chain
    repo.close_chain = _explode  # type: ignore[method-assign]
    try:
        with pytest.raises(SubtaskChainError):
            repo.transition(task, TaskState.FAILED, reason="unhandled error")
    finally:
        repo.close_chain = original  # type: ignore[method-assign]

    relida = repo.get(task.id)
    assert relida is not None
    assert relida.status == TaskState.ANALYZING, (
        "a task não pode ficar terminal com a cadeia aberta"
    )
    assert repo.running_subtasks(task.id), "o estágio segue em execução"

    # com o fechamento funcionando, a transição acontece e a invariante vale
    repo.transition(relida, TaskState.FAILED, reason="unhandled error")
    assert repo.running_subtasks(task.id) == []


# --------------------------------------------------- eventos subtask_*


def test_eventos_subtask_carregam_os_campos_da_f3(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    repo.transition(task, TaskState.ANALYZING, reason="start")
    run_id = _agent_run(repo, task.id, "analyzer")
    repo.attach_agent_run(task.id, run_id)
    repo.transition(task, TaskState.RETRIEVING_MEMORY, reason="memory")
    repo.transition(task, TaskState.PLANNING, reason="planning")

    eventos = [
        evento
        for evento in repo.list_events(task.id)
        if str(evento["type"]).startswith("subtask_")
    ]
    criadas = len(repo.list_chain(task.id))
    tipos = [evento["type"] for evento in eventos]
    assert tipos[:criadas] == [EventType.SUBTASK_CREATED.value] * criadas
    assert EventType.SUBTASK_READY.value in tipos
    assert EventType.SUBTASK_STARTED.value in tipos
    assert EventType.SUBTASK_COMPLETED.value in tipos

    for evento in eventos:
        # campos novos da F3 (Issue #17)
        assert evento["sequence"] > 0
        assert evento["workspace_id"]
        assert evento["run_id"] == task.id
        assert evento["task_id"] == task.id
        assert evento["data"]["stage"] in STAGE_ORDER
        assert evento["data"]["subtask_id"]

    concluido = [
        evento
        for evento in eventos
        if evento["type"] == EventType.SUBTASK_COMPLETED.value
    ]
    assert concluido[0]["agent_run_id"] == str(run_id), (
        "o evento do estágio fechado tem que apontar o AgentRun que o executou"
    )
    sequencias = [evento["sequence"] for evento in eventos]
    assert sequencias == sorted(sequencias)


# --------------------------------------------------- ponta a ponta


class _FailNoOutputAdapter(FakeAgentAdapter):
    """Executor que morre exit 1 sem alterar arquivo — rejeição de infra."""

    async def continue_session(self, session, request):  # type: ignore[no-untyped-def]
        if request.role in {"executor", "corrector"}:
            agora = datetime.now(timezone.utc).isoformat()
            return AgentResult(
                session_id=session.id,
                agent_id=self.id,
                role=request.role,
                status="failed",
                exit_code=1,
                stdout="",
                stderr="crash simulado",
                command=["fake", self.id, request.role],
                cwd=str(self.project_path),
                started_at=agora,
                finished_at=agora,
            )
        return await super().continue_session(session, request)


def _service(project: Path) -> TaskService:
    return TaskService(load_config(project, fake_agents=True), verbose=False)


def test_run_completo_percorre_a_cadeia_inteira(project: Path) -> None:
    service = _service(project)
    task = service.create_task(
        "Crie um modulo Python com funcao soma, testes e documentacao",
        max_iterations=2,
    )
    done = asyncio.run(service.run_task(task.id))
    assert done.status == TaskState.COMPLETED, f"error={done.error}"

    cadeia = service.repo.list_chain(task.id)
    estagios = _por_estagio(cadeia)
    assert set(estagios) == set(STAGE_ORDER)
    assert all(
        tentativas[-1]["status"] == SubtaskState.DONE.value
        for tentativas in estagios.values()
    ), {stage: [t["status"] for t in v] for stage, v in estagios.items()}
    # INVARIANTE: terminal sem nenhuma subtarefa RUNNING
    assert service.repo.running_subtasks(task.id) == []
    # relógio por estágio
    assert all(row["started_at"] and row["finished_at"] for row in cadeia)
    # o estágio que rodou agente aponta o AgentRun dele
    assert estagios["execute"][-1]["agent_run_id"] is not None


def test_run_com_falha_de_infra_registra_tentativa_nova(project: Path) -> None:
    service = _service(project)
    for name in ("claude", "codex", "opencode"):
        service.registry._adapters[name] = _FailNoOutputAdapter(name, project)
    task = service.create_task(
        "Crie um modulo Python com funcao soma, testes e documentacao",
        max_iterations=3,
    )
    done = asyncio.run(service.run_task(task.id))
    assert done.status in {TaskState.INCOMPLETE, TaskState.FAILED}

    tentativas = _por_estagio(service.repo.list_chain(task.id))["execute"]
    assert len(tentativas) >= 2, "a falha de infra tem que abrir tentativa NOVA"
    assert tentativas[0]["status"] == SubtaskState.FAILED.value
    assert "AGENT-FAILED-NO-OUTPUT" in tentativas[0]["payload"]["error"]
    assert tentativas[0]["finished_at"]
    assert [row["attempt"] for row in tentativas[:2]] == [1, 2]
    assert tentativas[1]["replaces_id"] == tentativas[0]["id"]
    # INVARIANTE: terminal sem nenhuma subtarefa RUNNING, mesmo terminando mal
    assert service.repo.running_subtasks(task.id) == []


def test_status_e_cli_mostram_a_cadeia(project: Path) -> None:
    service = _service(project)
    task = service.create_task(
        "Crie um modulo Python com funcao soma, testes e documentacao",
        max_iterations=2,
    )
    asyncio.run(service.run_task(task.id))

    estado = service.status(task.id)
    assert _estagios_em_ordem(estado["chain"])[: len(STAGE_ORDER)] == list(
        STAGE_ORDER
    )
    assert estado["current_stage"] is None  # terminal: ninguém executando

    runner = CliRunner()
    texto = runner.invoke(
        app,
        ["task", "status", task.id, "--project", str(project), "--text"],
    )
    assert texto.exit_code == 0, texto.output
    for stage in STAGE_ORDER:
        assert f"{stage}: " in texto.output, texto.output

    saida_json = runner.invoke(
        app, ["task", "status", task.id, "--project", str(project)]
    )
    assert saida_json.exit_code == 0
    dados = json.loads(saida_json.output)
    assert len(dados["chain"]) >= len(STAGE_ORDER)


def test_estagios_cobrem_os_estados_do_pipeline() -> None:
    """Nenhum estado de meio de pipeline pode ficar fora da cadeia."""
    assert set(STAGE_BY_TASK_STATE.values()) == set(STAGE_ORDER)


# --------------------------------------------------- migração


def test_migracao_de_subtasks_ida_e_volta(tmp_path: Path) -> None:
    database = tmp_path / "legacy.db"
    with sqlite3.connect(database) as connection:
        connection.executescript(
            """
            CREATE TABLE subtasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id VARCHAR(32) NOT NULL,
                role VARCHAR(64) NOT NULL,
                description TEXT NOT NULL,
                status VARCHAR(64) DEFAULT 'pending',
                payload_json TEXT DEFAULT '{}'
            );
            CREATE INDEX ix_subtasks_task_id ON subtasks(task_id);
            INSERT INTO subtasks (task_id, role, description, status, payload_json)
            VALUES ('t1', 'executor', 'API', 'merged', '{"files": ["a.py"]}');
            """
        )
    antes = sqlite3.connect(database).execute("SELECT * FROM subtasks").fetchall()

    subprocess.run(
        [sys.executable, str(MIGRATION), "--database", str(database), "--direction", "up"],
        check=True,
        capture_output=True,
    )
    with sqlite3.connect(database) as connection:
        colunas = {
            row[1] for row in connection.execute("PRAGMA table_info(subtasks)")
        }
        assert {"stage", "position", "depends_on", "agent_run_id"} <= colunas
        # linha legada continua legível e com as colunas novas NULAS — é isso
        # que permite o runtime antigo seguir inserindo até reiniciar
        legada = connection.execute(
            "SELECT stage, position, agent_run_id FROM subtasks WHERE task_id='t1'"
        ).fetchone()
        assert legada == (None, None, None)

    subprocess.run(
        [sys.executable, str(MIGRATION), "--database", str(database), "--direction", "down"],
        check=True,
        capture_output=True,
    )
    with sqlite3.connect(database) as connection:
        assert [
            row[1] for row in connection.execute("PRAGMA table_info(subtasks)")
        ] == ["id", "task_id", "role", "description", "status", "payload_json"]
        assert connection.execute("SELECT * FROM subtasks").fetchall() == antes


def test_migracao_recusa_downgrade_com_cadeia_gravada(tmp_path: Path) -> None:
    repo = _repo(tmp_path)
    task = _task(repo, tmp_path)
    _chain(repo, task)
    resultado = subprocess.run(
        [
            sys.executable,
            str(MIGRATION),
            "--database",
            str(tmp_path / "orchestrator.db"),
            "--direction",
            "down",
        ],
        capture_output=True,
        text=True,
    )
    assert resultado.returncode != 0
    assert "chained subtasks exist" in resultado.stderr

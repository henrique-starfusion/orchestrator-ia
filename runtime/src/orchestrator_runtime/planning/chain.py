"""Cadeia de subtarefas do laço — decomposição VERTICAL, por estágio (Issue #18).

Até a 0.4.87 cada estágio era só um ESTADO de uma única linha em `tasks`: quem
olhava o painel via uma linha trocando de rótulo, sem saber o que já fechou nem o
que falta. Aqui o roteiro escolhido por `detect_loop` vira uma CADEIA: uma
subtarefa por estágio, encadeada pela dependência, cada uma com o próprio estado,
o próprio relógio e a própria referência ao AgentRun que a executou.

Não confundir com `execution/fanout.py`: aquilo decompõe HORIZONTALMENTE, por
arquivo, para paralelizar. Aqui é vertical e sequencial. Os dois coexistem — o
estágio `execute` pode abrir subtarefas paralelas por escopo.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from orchestrator_runtime.planning.loops import LoopSpec


@dataclass(frozen=True)
class StageSpec:
    """Um estágio da cadeia, pronto para virar linha em `subtasks`."""

    stage: str
    role: str
    description: str
    payload: dict[str, Any] = field(default_factory=dict)

    def as_row(self) -> dict[str, Any]:
        return {
            "stage": self.stage,
            "role": self.role,
            "description": self.description,
            "payload": dict(self.payload),
        }


# Estágios OBSERVÁVEIS do runtime, na ordem em que o pipeline os percorre. São
# estes que a task realmente atravessa — marcar como concluído um estágio que o
# runtime não consegue observar seria inventar evidência.
STAGE_ORDER: tuple[str, ...] = (
    "analyze",
    "plan",
    "execute",
    "test",
    "validate",
    "document",
)

_STAGE_ROLES: dict[str, str] = {
    "analyze": "analyzer",
    "plan": "planner",
    "execute": "executor",
    "test": "tester",
    "validate": "validator",
    "document": "documenter",
}

# Executor que abre o AgentRun lógico no instante em que a subtarefa entra em
# RUNNING. Estágios internos identificam o módulo real; os demais começam no
# dispatcher e são assumidos pelo CLI escolhido antes de ele executar.
_STAGE_EXECUTORS: dict[str, str] = {
    "analyze": "orchestrator_runtime.planning.analyzer",
    "plan": "orchestrator_runtime.tasks.service",
    "execute": "orchestrator_runtime.tasks.service",
    "test": "orchestrator_runtime.testing.runner",
    "validate": "orchestrator_runtime.tasks.service",
    "document": "orchestrator_runtime.documentation.updater",
}

_STAGE_LABELS: dict[str, str] = {
    "analyze": "Analisar o pedido e recuperar memória relevante",
    "plan": "Planejar a estratégia e escolher os agentes",
    "execute": "Executar a implementação",
    "test": "Rodar a suíte determinística",
    "validate": "Validar de forma independente",
    "document": "Revisar e atualizar a documentação afetada",
}

# O estágio do runtime que CARREGA as etapas declaradas pelo laço. As etapas de
# `LoopSpec.stages` são o contrato do executor — é ele quem as cumpre, dentro do
# estágio `execute`.
LOOP_STAGE_HOST = "execute"


def chain_stages(loop: LoopSpec | None) -> tuple[StageSpec, ...]:
    """Estágios da cadeia para o laço escolhido (ou o roteiro padrão sem laço).

    Com laço, as ETAPAS DECLARADAS por ele (`LoopSpec.stages`) viram subtarefas
    de verdade — uma linha cada, na ordem do roteiro, dentro do estágio que as
    executa (`execute`). Antes disto o roteiro ficava só num campo do payload e
    o painel mostrava um único "Executar a implementação" genérico, escondendo
    justamente o que o laço prometeu cumprir.

    As irmãs de um mesmo estágio andam JUNTAS: o runtime observa a entrada e a
    saída do estágio, não cada etapa isolada, e o executor cumpre o roteiro
    inteiro numa passada. Marcar uma etapa como concluída sozinha seria inventar
    evidência que ninguém mediu.
    """
    specs: list[StageSpec] = []
    for stage in STAGE_ORDER:
        base = _STAGE_LABELS[stage]
        if loop is None:
            specs.append(
                StageSpec(
                    stage=stage,
                    role=_STAGE_ROLES[stage],
                    description=base,
                    payload={"stage": stage, "executor": _STAGE_EXECUTORS[stage]},
                )
            )
            continue

        rotulo = f"{base} — /{loop.id}: {loop.title}"
        if stage != LOOP_STAGE_HOST or not loop.stages:
            specs.append(
                StageSpec(
                    stage=stage,
                    role=_STAGE_ROLES[stage],
                    description=rotulo,
                    payload={
                        "stage": stage,
                        "loop": loop.id,
                        "executor": _STAGE_EXECUTORS[stage],
                    },
                )
            )
            continue

        total = len(loop.stages)
        for indice, etapa in enumerate(loop.stages, start=1):
            specs.append(
                StageSpec(
                    stage=stage,
                    role=_STAGE_ROLES[stage],
                    description=f"/{loop.id} {indice}/{total}: {etapa}",
                    payload={
                        "stage": stage,
                        "loop": loop.id,
                        "loop_step": indice,
                        "loop_step_total": total,
                        "loop_step_text": etapa,
                        "executor": _STAGE_EXECUTORS[stage],
                    },
                )
            )
    return tuple(specs)

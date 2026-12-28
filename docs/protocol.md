# Protocolo Engine/Client

O contrato público tem uma única fonte: modelos Pydantic do Engine. A cadeia
versionada é:

```text
runtime/src/orchestrator_runtime/**/*.py (Pydantic)
  -> packages/protocol/schemas/*.json
  -> packages/protocol/src/*.ts
```

`runtime/src/orchestrator_runtime/protocol/registry.py` registra 21 entidades de
domínio e o handshake. `Task`, `Plan` e `Event` apontam diretamente para
`TaskRecord`, `OrchestrationPlan` e `RuntimeEvent`; seus campos não são
redefinidos. Entidades persistidas que antes existiam apenas como linhas
SQLAlchemy e as entidades novas ficam em `protocol/models.py`.

## Entidades

| Existentes | Novas nesta fase |
|---|---|
| Task, Plan, AgentRun, Iteration, ValidationRound, ValidationIssue, TestRun, RoutingDecision, Memory, Artifact, Event | Workspace, Session, Message, Run, Subtask, Approval, FileChange, Diff, Worktree, Diagnostic |

`Session`, `Message` e `Run` são persistidas pelo Engine nas tabelas `sessions`,
`messages` e `runs`. Cada task cria um Run compatível (`run.id == task.id`),
atualizado no mesmo ponto comum que persiste a transição. O acesso passa por
`TaskRepository`; `Base.metadata.create_all` cria as tabelas aditivas.

`Subtask` carrega a cadeia de estágios do laço (0.4.88): `stage`, `position`,
`depends_on`, `attempt`, `replaces_id`, `started_at`, `finished_at` e
`agent_run_id`. Campos aditivos e opcionais — `stage` nulo continua descrevendo
a subtarefa de fan-out. `EventType` ganhou o namespace `subtask_*`
(`subtask_created`, `subtask_ready`, `subtask_started`, `subtask_completed`,
`subtask_failed`, `subtask_skipped`, `subtask_cancelled`); nenhum tipo foi
removido ou renomeado, então a versão de protocolo segue `1.0.0`.

`RuntimeEvent` inclui `id`, `sequence`, `workspace_id`, `session_id`, `run_id`,
`task_id` e `agent_run_id`. Campos aditivos aceitam `null`; a persistência
resolve workspace/run da task, atribui `sequence` sem buraco por workspace e
recusa duplicata pelo `id`. `subscribe(workspace_id, since_sequence)` devolve o
sufixo durável exato. Ao chegar a estado terminal, heartbeats são compactados
por tipo, mantendo contagem, maior intervalo e limites da faixa original.

## Gerar e verificar

```powershell
npm --prefix packages/protocol run generate
npm --prefix packages/protocol run check:generated
npm --prefix packages/protocol test
```

O primeiro comando exporta JSON Schema com ordenação estável e gera TypeScript
com `json-schema-to-typescript`. Todo arquivo em `packages/protocol/src/*.ts`
leva o banner `GENERATED FILE. DO NOT EDIT.`. O gate pytest
`test_committed_schemas_match_canonical_pydantic_models` compara bytes dos
schemas com `model_json_schema()`; alteração Pydantic sem regeneração falha na
suíte local usada como CI. `Test-Protocol.ps1` também recusa qualquer `.ts` sem
o banner e executa os contract tests TypeScript.

As fixtures `event.valid.json` e `task.valid.json` são as mesmas nos dois lados:
pytest valida com Pydantic; Node valida com Ajv e compila o consumo contra os
tipos TypeScript gerados.

## Versionamento e handshake

O pacote/runtime está em 0.4.89. O protocolo tem versão independente `1.0.0`,
definida em `protocol/version.py`. `OrchestratorMcpTools.handshake()` devolve:

```json
{
  "protocol_version": "1.0.0",
  "runtime_version": "0.4.89",
  "code_fingerprint": "<fingerprint carregado>",
  "capabilities": ["events", "mcp", "messages", "runs", "sessions", "tasks"]
}
```

O mesmo objeto aparece aditivamente em `orchestrator_health.handshake` e na tool
`orchestrator_handshake`. Cliente com major diferente deve recusar conexão.
Dentro do mesmo major, campo novo entra opcional; remoção ou mudança semântica
exige major novo.

Não existe workflow ativo em `.github/workflows/`. A verificação de drift vive
na suíte `python -m pytest runtime/tests -q`, conforme a política atual do
repositório.

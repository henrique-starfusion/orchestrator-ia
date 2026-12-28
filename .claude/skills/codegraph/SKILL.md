---
name: codegraph
description: Usar CodeGraph para localizar codigo, mapear dependencias, fluxo e impacto. Use antes de grep/find/leitura ampla quando `.codegraph/` existir na raiz do repositorio. Nao use Graphify.
---

# CodeGraph

Um repositorio usa CodeGraph quando `.codegraph/` existe na raiz.

**Neste repositorio nao existe `.codegraph/` na raiz — logo CodeGraph nao se
aplica aqui por padrao.** Use `Read`, `Grep` e `Glob`. Indexar e decisao do
dono; nao rode `codegraph init` por conta propria. Esta skill continua valendo
para os projetos da frota que estejam indexados, e passa a valer aqui no dia em
que `.codegraph/` for criado.

## Quando usar

- Antes de localizar ou entender codigo por busca ampla.
- Ao mapear fluxo entre handlers, consumers, services, componentes, controllers, jobs, filas ou integracoes.
- Ao avaliar impacto de uma mudanca.
- Ao orientar subagentes que precisam analisar codigo.

## Como usar

1. Verifique se `.codegraph/` existe na raiz.
2. Prefira MCP `codegraph_explore` quando disponivel.
3. Se MCP nao estiver disponivel, use shell:

```bash
codegraph explore "<simbolo, arquivo ou pergunta>"
```

## Regras

- Nao inicialize ou reinstale indice por conta propria; indexacao e decisao do usuario.
- Nao rode `graphify`, `graphify update` ou scripts em `graphify-out`.
- Nao exija atualizacao manual ao encerrar tarefa; o CodeGraph local e mantido pelo watcher/infra propria.
- Para strings pontuais conhecidas, `rg` ainda e aceitavel; para relacoes e impacto, use CodeGraph primeiro.

## Exemplo

```bash
codegraph explore "fluxo de uma task de RECEIVED ate COMPLETED no TaskService"
codegraph explore "TaskState assert_transition ALLOWED_TRANSITIONS"
codegraph explore "runtime/src/orchestrator_runtime/routing/manager.py"
```

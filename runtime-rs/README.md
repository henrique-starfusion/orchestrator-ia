# Runtime em Rust

Reescrita de `runtime/` (Python). O orquestrador é um CLI: o trabalho acontece na
máquina do usuário e a IA fica no ai-host, no lugar das CLIs de agente (`claude`,
`codex` e outras). O runtime Python continua sendo o principal até haver paridade.
Nada em `bin/`, no instalador ou no pacote npm usa este diretório ainda.

## Como o trabalho é dividido

O ai-host recebe a conversa e devolve texto ou pedidos de função
(`POST /v1/responses`). Ele não vê o projeto. Este binário executa cada pedido aqui e
devolve o resultado, até o modelo concluir.

| Papel | Ferramentas |
|---|---|
| planejador, validador | `read_file`, `list_files`, `search` |
| executor, corretor | as de leitura, `replace_in_file`, `write_file`, `run_command` |

As ferramentas de arquivo não saem do projeto, nem por link simbólico, e não gravam em
`.git` nem no banco do orquestrador. **`run_command` não tem essa barreira:** é um shell
com as permissões do usuário, como já era com as CLIs. O conteúdo lido segue para o
provedor do modelo, também como antes.

## Uso

```sh
cargo build --release
orchestrator-runtime-rs agent run --role executor --model claude/default --prompt "..."
orchestrator-runtime-rs task list|logs|artifacts     # somente leitura
```

| Variável | Uso |
|---|---|
| `ORCHESTRATOR_AI_HOST_URL` | Base com `/v1`. Exige `https://`, exceto em localhost |
| `ORCHESTRATOR_AI_HOST_TOKEN_FILE` ou `ORCHESTRATOR_AI_HOST_TOKEN` | Token de serviço |
| `ORCHESTRATOR_AI_HOST_CA_FILE` | Certificado PEM, se o ai-host usar um próprio |
| `ORCHESTRATOR_AI_HOST_TIMEOUT_SECS` | Prazo de cada chamada, 240 por padrão |

Este repositório é público. Não grave nele endereço, token ou certificado.

## Diferenças intencionais em relação ao Python

- Trabalho commitado pelo executor aparece nos arquivos alterados (issue #30). Se o
  histórico for reescrito ou a branch mudar, o resultado traz um aviso.
- Nomes de arquivo com acento são reconhecidos. O Python recebe o nome escapado pelo git.
- `task list` só lê. No Python ele também varre a fila e altera tarefas.
- Estado, gravação e evento de uma transição ficam na mesma transação do SQLite.

## Situação

Base de comparação: runtime Python 0.4.85. Um banco de versão mais nova é recusado.

| Parte | Situação |
|---|---|
| Estados, modelos, tarefas e eventos no SQLite | pronto |
| Arquivos alterados | pronto |
| Cliente do ai-host, ferramentas e laço de um agente | pronto, testado contra servidor simulado |
| `task list`, `logs`, `artifacts` | pronto |
| Esquema de eventos e subtarefas posterior à 0.4.85 | falta |
| Fluxo completo: `run`, planejamento, roteamento, testes, validação, correção, memória | falta |
| Fila, concorrência, `status`, `watch`, `cancel`, `resume` | falta |
| Servidor MCP | falta |
| Troca em `bin/orchestrator.js` e distribuição do binário | falta |

## Verificação

```sh
cargo test
cargo clippy --all-targets
pip install -e ../runtime && python parity/check.py   # compara com o Python
```

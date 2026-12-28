# Runtime em Rust

Reescrita de `runtime/` (Python). O orquestrador é um CLI: o trabalho acontece na
máquina do usuário e a IA fica no ai-host, no lugar das CLIs de agente (`claude`,
`codex` e outras). O runtime Python continua sendo o principal até haver paridade.
Nada em `bin/`, no instalador ou no pacote npm usa este diretório ainda.

A versão em Rust começa na 1.0.0 e segue daí. A linha 0.4.x é a do runtime Python.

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
provedor do modelo, também como antes. A exceção é o token do ai-host, trocado por um
aviso em todo pedido; um comando que o codifique antes ainda passaria.

## Uso

```sh
cargo build --release
orchestrator-runtime-rs run --prompt "..."            # o fluxo inteiro
orchestrator-runtime-rs resume <id> ...              # responde a uma pergunta e continua
orchestrator-runtime-rs cancel <id>
orchestrator-runtime-rs agent run --role executor --model claude/default --prompt "..."
orchestrator-runtime-rs task list|logs|artifacts     # somente leitura
```

O acesso ao ai-host vem de `~/.orchestrator-ia/ai-host.env`, com uma linha
`NOME=valor` para cada item abaixo, ou de variáveis de ambiente, que valem mais que o arquivo.
`ORCHESTRATOR_AI_HOST_CONFIG` aponta para outro arquivo.

| Nome | Uso |
|---|---|
| `ORCHESTRATOR_AI_HOST_URL` | Base com `/v1`. Exige `https://`, exceto em localhost |
| `ORCHESTRATOR_AI_HOST_TOKEN_FILE` ou `ORCHESTRATOR_AI_HOST_TOKEN` | Token de serviço |
| `ORCHESTRATOR_AI_HOST_CA_FILE` | Certificado PEM, se o ai-host usar um próprio |
| `ORCHESTRATOR_AI_HOST_TIMEOUT_SECS` | Prazo de cada chamada, 240 por padrão |

Este repositório é público. Não grave nele endereço, token ou certificado.

## O fluxo de `run`

1. **Planejar**: um agente que só lê escreve o plano, entregue a quem desenvolve.
2. **Desenvolver**: o executor altera os arquivos.
3. **Testar**: rodam as suítes da raiz e as das subpastas que a tarefa tocou. Falha que
   já existia antes da tarefa não conta contra ela; para saber disso, todas rodam uma vez
   enquanto o planejador trabalha.
4. **Validar**: um modelo de outro provedor lê o resultado, o diff e a saída dos testes.
5. **Corrigir**: suíte quebrada ou reprovação volta ao executor e repete 3 e 4, até
   aprovar ou chegar ao limite de voltas.

`run` sai com 0 só quando a tarefa foi concluída, com 3 quando espera uma resposta
(use `resume`) e com 130 em Ctrl+C, que cancela a tarefa. Um projeto executa uma tarefa
por vez: enquanto não há fila, a segunda é recusada. `cancel` libera o projeto, e uma
tarefa sem sinal de vida há 15 minutos é encerrada pela próxima.

## Diferenças intencionais em relação ao Python

- Sem validação independente a tarefa termina INCOMPLETE, nunca aprovada. Vale também
  quando o ai-host troca a rota e o validador acaba no provedor de quem escreveu.
- O plano do modelo chega ao executor. No Python ele se perdia.
- Relatório do executor e veredito vêm em JSON com esquema, não extraídos por regex.
- Projeto sem suíte de testes não é reprovado por isso, e a mera existência da pasta
  `tests` não vale como aprovação: o validador julga.
- Suíte de subpasta roda mesmo quando a raiz também tem uma, se for de outra tecnologia.
- A revisão de documentação só confere os links dos `.md` alterados.

- Trabalho commitado pelo executor aparece nos arquivos alterados (issue #30). Se o
  histórico for reescrito ou a branch mudar, o resultado traz um aviso.
- Nomes de arquivo com acento são reconhecidos. O Python recebe o nome escapado pelo git.
- `task list` só lê. No Python ele também varre a fila e altera tarefas.
- Estado, gravação e evento de uma transição ficam na mesma transação do SQLite.

## Situação

Base de comparação: runtime Python 0.4.89. Banco anterior à 0.4.88 é recusado: atualize o
orquestrador do projeto, que as migrações dele o convertem.

| Parte | Situação |
|---|---|
| Estados, modelos, tarefas e eventos no SQLite | pronto |
| Arquivos alterados | pronto |
| Cliente do ai-host, ferramentas e laço de um agente | pronto, testado contra servidor simulado |
| `task list`, `logs`, `artifacts` | pronto |
| Planejar, desenvolver, testar, validar e corrigir: `run` e `resume` | pronto, testado contra servidor simulado |
| Eventos com sequência e Runs (0.4.87) | pronto |
| Cadeia de estágios em `subtasks` (0.4.88) | encerra a do Python; ainda não cria a própria |
| Engine Server (0.4.89) | falta |
| Teste com o ai-host real e no Windows | falta |
| Skills, regras e agentes do projeto nos prompts, aprendizado na memória, execução paralela | falta |
| Fila, concorrência, `status`, `watch` | falta |
| Servidor MCP | falta |
| Troca em `bin/orchestrator.js` e distribuição do binário | falta |

## Verificação

```sh
cargo test
cargo clippy --all-targets
pip install -e ../runtime && python parity/check.py   # compara com o Python
```

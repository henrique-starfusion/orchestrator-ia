# Runtime em Rust

Reescrita de `runtime/` (Python) e motor padrão do comando `orchestrator`, sem
fallback para Python. O trabalho acontece na máquina do usuário e os modelos
são acessados pelo ai-host, configurado em `~/.orchestrator-ia/ai-host.env`.

A versão do binário Rust é independente da versão do pacote npm. O pacote inclui
as fontes e o manifesto `runtime-binaries.json`. `install` e `update` avisam
quando falta um binário compatível, sem baixar nem compilar automaticamente.

```sh
orchestrator runtime install
orchestrator runtime status
```

Sem opção, `runtime install` baixa um binário publicado para a versão, o sistema
e a arquitetura atuais, ou compila com Cargo se não houver binário publicado.
Use `--download` para exigir o download: ele usa HTTPS e confere tamanho e
SHA-256 antes de executar o arquivo. O manifesto inicial não lista nenhum
binário publicado. Use `--build` para forçar a compilação em uma pasta
temporária (Cargo pode baixar dependências), ou `--from <arquivo>` para usar um
executável local.
O comando confere a versão antes de trocar o arquivo
em `~/.orchestrator-ia/bin`. A CLI procura `ORCHESTRATOR_RUNTIME_BIN` primeiro,
depois `runtime-rs/target/release` e por fim a instalação no perfil. O nome é
`orchestrator-runtime-rs` (`.exe` no Windows). Reinicie os clientes MCP abertos
após a troca. No clone, também é possível usar `cargo build --release` diretamente.
O status mostra o binário selecionado, a versão, a impressão digital e apenas o
estado da configuração do ai-host, sem testar a conexão.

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

## Contexto do projeto enviado aos modelos

O runtime usa o primeiro arquivo de convenções legível, na ordem `AGENTS.md`,
`CLAUDE.md` e `.claude/CLAUDE.md`. Planejador, executor e corretor também
recebem caminhos e descrições de regras, skills e agentes descobertos nas
pastas de configuração do projeto. O validador recebe só a seção de regras:
ele deve ler a regra e citar arquivo e linha se reprovar por descumprimento.
Os corpos desses arquivos de referência não são anexados ao pedido.

A seleção é determinística, sem chamada adicional ao modelo, e considera o
pedido, a linguagem e os globs dos arquivos alterados. Ela é refeita a cada
chamada de agente do fluxo. Entram regras `alwaysApply` e até seis outras regras
relevantes, até doze agentes e até cinco skills por padrão. Os tetos das seções
são 6 KiB para regras e 3 KiB para cada uma das demais. O texto informa quantos
itens ficaram de fora e suas pastas. `task watch` mostra as escolhas registradas
em eventos `routing_decided`, com segredos ocultos nos caminhos. Caminhos citados
entre aspas retas ou curvas, com itálico ou negrito, ou com linhas como
`cores.txt:10-20`, também entram na seleção.

O pedido do usuário e as instruções do orquestrador prevalecem sobre as
convenções do projeto. Não se delega nem se chama outro orquestrador; commit,
push e mudança de versão exigem pedido explícito do usuário. O validador não
reprova por desobedecer a essas partes excluídas. Skills são material de
consulta e agentes do projeto são guias de escopo.

Diferentemente do Python, o Rust não consulta as skills da pasta do usuário e
não segue links para fora do projeto. Em `policies.json`, só
`skill_selection.enabled` e `skill_selection.max_skills` se aplicam nesse bloco;
`model_tier`, `timeout_s` e `include_user_global` não têm efeito.

## Aprendizado entre tarefas

Ao encerrar uma tarefa, o runtime tenta gravar um episódio e um aprendizado
compatível com o Python no SQLite. O aprendizado registra objetivo, resultado,
nota, modelos, arquivos, estado das suítes, bloqueios e recomendações. Não inclui
o relato dos agentes nem a saída bruta dos testes. Os segredos são ocultados
antes dos cortes e da gravação. Delegações não geram aprendizado.

O aprendizado também é exportado para `.orchestrator/memory/learnings/<id>.md`.
A substituição de `index.json` é atômica e mantém até 200 entradas. Um índice
ilegível é preservado e gera aviso. Esses arquivos não contam como alterações
da tarefa. Falhas de memória não mudam o estado final da tarefa.

Planejador, executor e corretor recebem até três registros anteriores, com no
máximo 1 KiB de conteúdo por registro. São dados que podem estar desatualizados,
não instruções. O validador não os recebe. Assim como na busca MCP, a relevância
exige palavras inteiras em comum e ignora termos frequentes. Um episódio não
repete um aprendizado da mesma tarefa no contexto enviado ao modelo.

Em `policies.json`, `context_compaction.enabled: false` desativa a gravação do
resumo e do aprendizado; `save_learning_before_compact: false` mantém só o resumo.
`digest_max_chars` define o limite do resumo (1500 caracteres por padrão).
`task result` e `orchestrator_result` expõem `session_digest` e `learning_path`
quando disponíveis. Ao contrário do Python, o Rust não compacta os arquivos de
resultados nem escreve em `.wolf`.

## Uso

```sh
cargo build --release
orchestrator-runtime-rs run --prompt "..."            # o fluxo inteiro
orchestrator-runtime-rs run --background --scope src/auth --scope docs --prompt "Documente a autenticação em docs"
orchestrator-runtime-rs run --background --prompt "..." # volta logo; a tarefa segue sozinha
orchestrator-runtime-rs task resume <id> --message "..."   # responde a uma pergunta e continua
orchestrator-runtime-rs task cancel <id>
orchestrator-runtime-rs agent run --role executor --model claude/default --prompt "..."
orchestrator-runtime-rs task list|status|result|logs|artifacts <id>  # somente leitura
orchestrator-runtime-rs task watch <id>               # acompanha ao vivo até terminar ou parar
orchestrator-runtime-rs health                        # projeto e ai-host, sem usar um modelo
orchestrator-runtime-rs mcp                           # servidor MCP por stdio
```

Repita `--scope` para declarar os caminhos que a tarefa pode alterar. O runtime
normaliza barras, remove duplicatas e ordena os caminhos. Recusa valores vazios,
absolutos, com letra de unidade ou com segmentos `..` antes de criar a tarefa.
Caminhos ainda inexistentes são aceitos. Por padrão, o runtime Rust executa uma tarefa por projeto. Com `max_parallel_tasks` maior que 1 em `.orchestrator/config/policies.json`, tarefas com escopos declarados disjuntos podem rodar juntas, até o teto configurado. Escopo inferido não autoriza paralelismo. Veja o [exemplo na referência da CLI](../docs/cli-reference.md).

`task status`, `task result` e as consultas equivalentes no MCP mostram `scope` e
`scope_origin`: `declared` prevalece sobre `inferred`, e a ausência de ambos é
`unknown`. Uma tarefa na fila sem declaração aparece como `unknown` até ser
analisada. Use `--text` para ler o escopo em texto. As ferramentas `write_file` e
`replace_in_file` recusam escritas cujo caminho resolvido esteja fora do escopo
**declarado**. O escopo inferido não restringe escritas. Comandos de shell não são
bloqueados nem revertidos: quando o Git detecta um desvio, o runtime avisa o
agente na saída do comando, registra `scope_violation` e informa o desvio em
`task status`, `task result` e ao validador. A detecção não cobre arquivos ignorados
pelo Git. O validador avalia o desvio sem reprovar automaticamente.

Exigir ou citar um caminho no pedido não amplia o escopo, nem justifica um desvio.
Declare o caminho com `--scope` ou aprove a ampliação quando a tarefa perguntar.
Se um critério exigir um caminho fora do escopo, o executor ou corretor devolve
`scope_needed`. Com caminhos válidos ainda não
cobertos, a tarefa entra em `WAITING_FOR_USER` na mesma volta. O plano, os testes
de base, os arquivos já alterados e o tempo gasto são preservados, mesmo se o
processo encerrar durante a espera. A resposta não renova o prazo.

`Ampliar o escopo` acrescenta os caminhos solicitados, ignorando maiúsculas e
espaços nas pontas da resposta. `Manter o escopo` ou qualquer outra resposta
mantém o escopo. A resposta chega ao executor e ao validador; a parte recusada
não é exigida na validação e é indicada no relatório final. Se o executor voltar a
pedir apenas caminhos recusados, a tarefa segue para testes e validação quando já
há alterações; sem alterações, termina `INCOMPLETE`. São permitidas até duas
perguntas de escopo por tarefa, separadas das demais perguntas. A tarefa continua
cancelável durante a espera. Veja o [exemplo na referência da CLI](../docs/cli-reference.md#decidir-sobre-o-escopo).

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

## Uso pelo Claude

O servidor MCP deixa o Claude executar o orquestrador sem passos manuais:

```sh
claude mcp add orchestrator-ia-rs -- <caminho>/orchestrator-runtime-rs mcp --project <projeto>
```

| Ferramenta | O que faz |
|---|---|
| `orchestrator_run` | Inicia uma tarefa e volta com o `task_id`; aceita `scope`, uma lista de caminhos relativos |
| `orchestrator_status`, `orchestrator_events` | Andamento, sinal de vida e pergunta pendente |
| `orchestrator_result` | Relato, arquivos alterados, testes e veredito |
| `orchestrator_message` | Responde à pergunta de uma tarefa |
| `orchestrator_resume` | Continua uma tarefa cujo processo foi encerrado no meio ou que parou porque o ai-host não respondeu |
| `orchestrator_cancel` | Cancela |
| `orchestrator_health` | Confere projeto, endereço, certificado e token |
| `orchestrator_analyze` | Classifica o pedido e recomenda papéis sem chamar modelos nem criar tarefa |
| `orchestrator_agents` | Lista os modelos do ai-host, seus provedores e os papéis padrão |
| `orchestrator_memory_search` | Busca memórias existentes, sem criar banco |
| `orchestrator_handshake` | Informa versões, identidade do binário e capacidades disponíveis |
| `orchestrator_delegate` | Pede uma opinião de leitura a um único modelo, como `planner` ou `validator` |

Os nomes são os do servidor em Python. O argumento `workspace` só aceita pastas dentro do
projeto em que o servidor foi aberto. Para alterar código, use `orchestrator_run`.

Após `orchestrator_run`, chame `orchestrator_status` com `task_id` e
`wait_seconds: 50`. Passe o `cursor` da resposta anterior na próxima chamada
para não perder mudanças entre consultas. A espera termina quando o estado,
o estágio ou a volta muda, a tarefa para ou pede resposta, ou o prazo vence.
Sinais de vida e passos comuns não encerram a espera. São permitidas até oito
esperas simultâneas por servidor MCP. Use `details: true` para incluir a cadeia
e os últimos passos; sem os parâmetros novos, o formato e a espera padrão do SQLite
são preservados. Durante uma espera, bloqueios transitórios do SQLite são tentados
novamente até o prazo. Para uma tarefa interrompida, `next_action` indica se é
possível retomar ou se é preciso cancelar.
Se `orchestrator_run` avisar que a tarefa pode cair com a sessão, use
`orchestrator_resume` caso isso aconteça.

Diferenças em relação ao Python:

- `orchestrator_analyze` faz análise estática, sem `confidence`, `recommended_strategy` ou
  `unknowns`. Não usa `constraints` nem `include_research`.
- `orchestrator_agents` lista modelos do catálogo do ai-host (`id` e `provider`), não estados
  e capacidades dos adaptadores locais. Os modelos padrão estão em `default_roles`.
- `orchestrator_memory_search` filtra `types` antes de limitar os candidatos, retorna 10
  resultados por padrão (até 50) e oculta segredos antes de cortar cada trecho.
- `orchestrator_handshake` não anuncia `sessions`. O `code_fingerprint` são os primeiros
  16 dígitos hexadecimais do SHA-256 do executável.
- `orchestrator_delegate` passa `context` como dados da consulta. Não retorna `run_id`,
  `exit_code`, `artifacts` nem `unresolved_issues`. A resposta traz `validated: false`: a
  conclusão de uma consulta não é uma tarefa aprovada. `timeout_seconds` é 600 por padrão,
  aceita no mínimo 1 e é limitado a 1800.

A delegação não ocupa o projeto nem entra na fila. O servidor continua atendendo outras
chamadas e só grava a delegação ao fim, em estado final. Para cancelar, envie
`notifications/cancelled` com o `requestId` da chamada; a chamada cancelada não recebe
resposta. Fechar a entrada também cancela delegações pendentes. Uma requisição HTTP já
em andamento pode continuar até receber resposta ou atingir seu próprio prazo.
Cada servidor aceita até quatro delegações simultâneas. A vaga só é liberada
quando o supervisor e a requisição ao ai-host terminam. Se informado, `model`
deve usar o formato `provedor/modelo`, por exemplo `claude/default`.

Na seleção de regras, os campos de frontmatter ilegíveis aparecem em `ignored_fields`
no evento `routing_decided`; os campos válidos continuam valendo. Quando o texto excede
o limite em bytes, as descrições menos relevantes saem primeiro e as de regras
`alwaysApply` são as últimas a sair.

A tarefa roda em um processo próprio, fora da árvore de quem a pediu: encerrar o servidor
MCP ou o terminal não a interrompe. No Windows, uma sessão do app do Claude pode proibir que
o processo saia do job dela. A resposta então traz um aviso, e a tarefa cai se a sessão for
encerrada. A saída fica em `.orchestrator/data/logs/<id>.log`.

Uma tarefa que caiu aparece com `interrupted: true` em `task status`. `resume <id>`, ou
`orchestrator_resume`, continua dela: aproveita o plano, os testes de antes da tarefa, o
último veredito e os arquivos já alterados, e recomeça só a volta interrompida. O prazo total
não é renovado: conta o tempo de execução até o último sinal de vida, gravado a cada 30
segundos, ou até o último ponto de retomada, o que for maior. O que mudar no projeto entre a
queda e a retomada conta como alteração da tarefa. Ao sair do estágio interrompido,
o Rust encerra a execução ainda aberta de um modelo como `failed`, com o motivo;
o aprendizado não a conta como sucesso. Execuções internas (`runtime`) continuam
sendo encerradas como `completed` ao avançar de estágio, como no Python.

Avisos de falha ao abrir as execuções da cadeia saem no acompanhamento ao vivo e
nos avisos do resultado. A revisão de integridade alerta sobre chamadas que desligam
testes, como `t.Skip` em Go e `Assert.Skip` em C#, não sobre o `Skip` do LINQ nem o
`skip` de iteradores Rust.

Uma tarefa que parou porque o ai-host não respondeu também aparece com `interrupted: true`,
e ainda com `paused: true`, o erro `ai_host_unavailable` e uma mensagem que explica a parada,
em `task status`, `task result` e nas ferramentas MCP equivalentes. Quando o ai-host voltar,
`resume <id>` ou `orchestrator_resume` continua no mesmo papel e na mesma volta. O tempo de
execução gasto até a parada é descontado do prazo total; o tempo em que ela ficou parada, não.

Durante uma suíte, `task status` e `orchestrator_status` mostram em `active_suite` o
comando, a pasta, se é uma execução de base e o tempo decorrido em segundos.

## Acompanhamento ao vivo

`task watch <id>`, `run` e `resume` em primeiro plano (na saída de erro) e o log da tarefa em
segundo plano mostram as mesmas linhas, com horário: etapa e volta, papel e modelo, arquivos
lidos, criados ou alterados, início e fim de cada comando e suíte, espera pelo modelo e cada
repetição, com motivo, tentativa e tempo de espera. Quando um passo demora, uma linha a cada
30 segundos diz o que está em andamento, há quanto tempo e o avanço da suíte: testes que
passaram e falharam (`cargo test`, `pytest -q`, `node:test`) ou a última linha da saída. Sem
agente nem suíte em andamento, a linha traz a etapa, a volta e há quanto tempo ela começou.
Uma falha ao ler ou mostrar o acompanhamento não impede a tarefa.

`task watch` começa na etapa atual. Opções:

| Opção | Efeito |
|---|---|
| `--all` | Desde o início da tarefa |
| `--verbose` | Inclui todos os sinais de vida |
| `--json` | Uma linha JSON por evento; os avisos vão para a saída de erro |
| `--interval N` | Segundos entre as leituras, 1 por padrão |
| `--timeout N` | Para de acompanhar depois de N segundos, sem cancelar a tarefa; 0 é sem limite |

Ele sai com 0 se a tarefa foi concluída, 1 em outro estado final ou se o processo dela morreu
(e então indica `resume`), 2 se `--timeout` esgotou, 3 se ela espera uma resposta e 4 se parou
por falta do ai-host. Ctrl+C sai com 130, e a tarefa continua.

`task status`, `orchestrator_status` e `orchestrator_events` trazem `current_step` (passo do
agente), `current_suite_step` (suíte, que na fase de base roda junto com o planejador) e
`last_signal_at`. Os passos são nulos em uma tarefa parada.

O avanço fica em memória, e só o sinal de 30 segundos o grava: a quantidade de saída de uma
suíte não muda o número de eventos.

O token do ai-host, cabeçalhos `Authorization`, `Bearer`, credenciais em URL e valores de
variáveis e opções com token, password, secret ou key no nome aparecem como `***`. Um segredo
codificado ou em outro formato ainda passaria. O conteúdo dos arquivos e as respostas do modelo
não são mostrados; o relato fica em `task result`.

## O fluxo de `run`

1. **Planejar**: um agente que só lê escreve o plano, entregue a quem desenvolve.
   Mencionar que o projeto já não compila ou que os testes já falhavam não
   seleciona por si só o roteiro de correção nem exige que a suíte passe. A
   descrição pode incluir um qualificador curto (`testes Angular`, `testes do
   .NET`, `suíte de testes do backend`, `testes de e-mail`)
   e uma causa na mesma oração. O runtime reconhece marcas de estado anterior
   (`já`, `desde ontem`, `antes desta tarefa`) e concessões como `mesmo que a
   compilação aponte erros`. Um pedido de correção ou outro sintoma ainda conta.
2. **Desenvolver**: o executor altera os arquivos.
3. **Testar**: rodam as suítes da raiz e as das subpastas que a tarefa tocou. As suítes
   de base começam enquanto o planejador trabalha. O runtime compara os nomes dos testes
   que falharam nos formatos reconhecidos, incluindo arquivo e suíte quando disponíveis.
   Em .NET e em Angular/TypeScript executados por `npm` ou `npx`, compara também
   erros de compilação por arquivo, código e mensagem, sem usar linha ou coluna
   como identidade. Repetições do mesmo diagnóstico na mesma posição não contam
   duas vezes; diagnósticos iguais em posições diferentes contam separadamente.
   Um total incompatível com a lista ou uma interrupção dos testes .NET sem
   diagnóstico correspondente torna a comparação inconclusiva. O total do .NET
   também é conferido quando o resumo inclui avisos ou duração. Diagnósticos
   do webpack no Angular também entram na lista, mesmo sem código. No Windows,
   o marcador `X [ERROR]` do Angular CLI é reconhecido também em stderr com cores
   ANSI. Um `X` sem `[ERROR]` não é marcador de diagnóstico. Se a base
   já não compilava, diagnósticos iguais não bloqueiam por si só, mas a compilação
   pode esconder falhas de etapas posteriores. Testes que falham só depois de a
   compilação avançar não são presumidos preexistentes. No .NET, a comparação
   pela saída normalizada ignora o progresso de restauração e variações de tempo,
   inclusive com vírgula decimal e com a mensagem do SDK em português
   `Determinando os projetos a serem restaurados...`.
   Sob `npm` ou `npx`, um total `Found N errors` sem diagnóstico reconhecido não
   impede que o runtime identifique e informe testes novos com falha. Se não
   identificar nenhum, compara a saída normalizada e o código de saída, pois a
   lista de testes sozinha não explica esse total. Um total incompatível com
   diagnósticos reconhecidos continua tornando a comparação inconclusiva.
   Uma lista inconsistente do Jest ou Vitest, uma falha do `node:test` sem origem
   identificável ou um nome ambíguo do pytest torna inconclusiva a comparação que
   não encontrou falhas novas. Quando a saída não lista os testes individuais, como
   em um erro de coleta do pytest, o runtime pode comparar a saída normalizada.
   Se Jest, Vitest ou `node:test` informam totais consistentes com zero falhas e o
   comando sai com erro, a falha é preexistente quando a saída normalizada e o
   código de saída coincidem com os da base. Erros não tratados do Vitest mantêm
   a comparação inconclusiva. Uma falha nova ou uma comparação inconclusiva
   (`not_compared`) bloqueia a tarefa. Em
   ambas as fases, cada suíte tem o prazo de `agent_timeout_by_role.tester`
   em `policies.json` (600 segundos por padrão), limitado pelo prazo restante da tarefa.
   O resultado e o pedido ao validador indicam as suítes interrompidas pelo prazo
   (`not_finished`) e o tempo gasto. Para suítes que falham ou excedem o prazo,
   o runtime guarda o final da saída e trechos em torno de falhas reconhecidas,
   incluindo diagnósticos de compilação e testes do .NET (em inglês e português)
   e do Angular (TypeScript e Karma). Se nenhum trecho for identificado, o
   validador e o corretor recebem o aviso e o final da saída disponível.
   A leitura é limitada a 32 MiB por fluxo (stdout e stderr). Acima desse teto,
   o runtime lê apenas o começo e o fim, descarta as linhas parciais nas bordas
   do corte, registra quantos bytes foram omitidos por fluxo e não usa a saída
   para comparar falhas com a base.
   Os segredos são ocultados antes de montar o trecho persistido.
4. **Validar**: um modelo de outro provedor lê o resultado, o diff e a saída dos testes.
5. **Corrigir**: suíte quebrada ou reprovação volta ao executor e repete 3 e 4, até
   aprovar ou chegar ao limite de voltas.

Quem escreve e para no meio continua na mesma volta, enquanto altera arquivos e sobra prazo
para testar e validar. Suíte por rodar não é trabalho pendente: vai em `unverified` no relato
e segue para os testes. Uma suíte cortada pelo prazo reprova a volta, mas não é entregue ao
corretor como defeito.

O histórico enviado ao modelo tem um orçamento de 384 KiB de JSON. Ao
ultrapassá-lo, o runtime reduz os resultados mais antigos em bloco, com alvo
de 192 KiB, para reutilizar o prefixo nas rodadas seguintes. As notas identificam
as chamadas que podem ser refeitas. Se a redução dos resultados for insuficiente,
argumentos grandes de chamadas antigas também podem ser abreviados. O pedido
original e a última rodada ficam inteiros na redução normal e podem, por si
sós, ultrapassar o orçamento. Se o ai-host responder `context_length_exceeded`,
o runtime reduz novamente a conversa e repete o turno até três vezes dentro
do prazo restante. Essa redução preserva pelo menos o resultado mais recente.
As chamadas e os resultados mantêm seus pares pelo `call_id`.

Depois que o cliente esgota as repetições do turno, erros de transporte e
respostas 429, 502, 503 ou 504 permitem recomeçar com uma conversa nova.
Executor e corretor recomeçam na mesma volta. Se já tinham alterado arquivos, o
novo pedido diz quais e manda continuar do que está no disco; as suítes e a
validação só rodam depois que o trabalho termina. Com mais de 200 arquivos, o
pedido mostra os primeiros e aponta a lista completa, em
`.orchestrator/data/runs/<id>.files.txt`, apagada quando a tarefa termina. O validador recomeça com os
resultados dos testes já executados. O limite compartilhado é de três recomeços,
com esperas de 15, 30 e 60 segundos sujeitas ao prazo e ao cancelamento. Cada
recomeço aparece em `task logs`.

Leituras, buscas e escritas em andamento aparecem no acompanhamento após cerca
de um segundo, sem um evento de início para cada chamada rápida. Em projetos
com Git, o fim de `run_command` distingue arquivos criados de alterados
(incluindo remoções), sem repetir caminhos já mostrados por uma ferramenta de
escrita. O evento lista até 200 caminhos e a linha de acompanhamento mostra
até 10, com a contagem dos demais. A detecção compara o estado do projeto e
pode incluir edições concorrentes. O acompanhamento oculta segredos em
caminhos e em valores de opções sensíveis, mesmo se começarem com hífen.

Ao esgotar o limite, a tarefa não é encerrada: ela para, guarda o ponto de
retomada e solta a trava. O `resume` de uma tarefa parada assim, ou a resposta a
uma pergunta, devolve os três recomeços. Responder não reinicia o prazo total:
conta o tempo gasto antes da pergunta, mas não o tempo de espera pela resposta.
Depois de registrado o ponto de retomada e a parada, a tarefa pode ser retomada
ou cancelada mesmo se a publicação do evento ou do resultado falhar.
O `resume` depois da queda do próprio
processo não devolve os recomeços. Antes da primeira alteração, o runtime
salva o plano e cada suíte de base assim que ficam prontos. Ao retomar,
reutiliza o plano e roda apenas as suítes pendentes, incluindo qualquer suíte
interrompida pela queda. Se o projeto mudou ou não foi possível confirmar que
continua igual, descarta os resultados da base, avisa e roda todas as suítes.
Se a parada foi no validador, a retomada roda as suítes de
novo e valida, sem chamar o executor. A tarefa para mesmo que o prazo restante já não
baste para outra conversa; nesse caso, é o `resume` que a encerra, com
`maximum_duration_seconds`. Se o processo cair durante a retomada, a próxima continua
na mesma volta e na mesma etapa. Enquanto a tarefa está parada, ela mantém o lugar
à frente da fila; `resume` continua a tarefa e `cancel` libera o projeto.

`run` e `resume` em primeiro plano saem com 0 ao concluir, 3 se a tarefa espera
resposta, 4 se ela parou por falta do ai-host, 130 em Ctrl+C e 1 nos demais casos.
Em primeiro plano, Ctrl+C cancela a própria tarefa, mesmo se ainda estiver na fila.
Após o cancelamento, `task result <id>` lista em `changed_files` as alterações
identificadas, inclusive quando o executor caiu ou recebeu Ctrl+C antes de responder.
Se o ponto de retomada estiver ilegível, o resultado informa em `warnings` que não
foi possível identificar os arquivos alterados. O mesmo aviso aparece no resultado
MCP (`orchestrator_result`) e HTTP (`GET /v1/tasks/{id}/result`).
Com `--background`, o código indica se a tarefa foi admitida ou enfileirada, não
se ela terminou com sucesso.

Por padrão, cada projeto executa uma tarefa por vez, em ordem de chegada. Com
`max_parallel_tasks` maior que `1`, uma tarefa só passa à frente se seu escopo
declarado não cruzar com o de nenhuma tarefa anterior na fila. Uma tarefa sem
escopo declarado roda sozinha, mesmo que tenha escopo inferido. Use `run --no-queue`
ou `queue: false` no MCP para recusar quando a admissão não for possível no registro.
Se um `run --no-queue` perder a vez entre o registro e a admissão, ele vai para a
fila em vez de ser recusado.
Se a tarefa anterior já terminou e ainda está
soltando a trava, a recusa espera brevemente e, se necessário, pede nova tentativa.
`run` em primeiro plano mostra a posição na saída
de erro e espera a vez. `run --background` e `orchestrator_run` voltam com o ID,
a posição e a tarefa da frente. O tempo de fila não conta no prazo de execução.
Se um `run` em primeiro plano for encerrado à força enquanto espera na fila,
a tarefa não é perdida: quando chegar a vez dela, roda em segundo plano.

Quando uma tarefa libera vaga, a fila pode iniciar várias tarefas elegíveis em
processos próprios. Com teto maior que `1`, perguntas, interrupções e pausas
reservam o escopo, mas não consomem vaga. Uma resposta que amplia o escopo ou
chega com o teto cheio pode ficar na fila sem perder a resposta nem o ponto de
retomada. `task status`, `task watch` e `orchestrator_status` mostram por que a
tarefa espera. `task watch` continua acompanhando quando a tarefa começa. `cancel`
também remove uma tarefa que ainda não começou. Se a fila ficar parada, um novo
`run` ou `orchestrator_status` pode fazê-la avançar. Sem configuração do ai-host,
o cancelamento continua valendo.

O resultado e o diff do validador não incluem mudanças fora do escopo da tarefa
atribuídas a uma vizinha, mesmo se ela já terminou. O resultado avisa quais
arquivos foram excluídos, pois um comando da própria tarefa também pode tê-los
alterado. As suítes de base e de cada volta usam uma trava exclusiva por projeto,
mas continuam lendo a árvore compartilhada. Se aparecer uma falha nova durante
uma escrita de outra tarefa, o runtime pode repetir a suíte uma vez. Ele solta a
trava antes de esperar pela vizinha. O `run` identifica a repetição e mostra seu
resultado. O registro de quem detém a trava é informativo: se a gravação falhar,
a suíte roda normalmente sob a trava. Uma falha que persiste continua bloqueante.
A comparação indica quando a base foi coletada durante a escrita de uma vizinha.

Com `max_parallel_tasks` igual a `2` em `.orchestrator/config/policies.json`,
execute em um projeto com `src/` e `docs/`:

```powershell
orchestrator run --background --scope src --prompt "Revise as mensagens de erro em src"
orchestrator run --background --scope docs --prompt "Atualize o guia de contribuição em docs"
$taskId = Read-Host 'ID de uma das tarefas exibidas acima'
orchestrator task status $taskId --text
```

O status mostra o motivo da espera e o ID da tarefa vizinha. Esperar pela trava
não consome o prazo da suíte, mas conta no prazo total da tarefa.
`task list`, `task status` e `task watch` só leem.

Ao avançar a fila, o runtime adota também tarefas em `RECEIVED` há pelo menos
30 segundos, sem dono e sem pedido de cancelamento, por ordem de chegada. Isso
inclui tarefas antigas esquecidas no banco.

```sh
orchestrator-runtime-rs run --background --prompt "Crie um README para este projeto"
orchestrator-runtime-rs run --no-queue --prompt "Revise o README deste projeto"
```

Para cancelar uma tarefa, rode `orchestrator-runtime-rs cancel ID`, substituindo
`ID` pelo identificador que `run --background` devolveu.

Após 15 minutos sem sinal, uma tarefa sem trava ou com trava solta e sem retomada
possível pode ser encerrada no próximo avanço da fila. Enquanto o dono mantém a
trava, esse prazo não libera o projeto.

## Diferenças intencionais em relação ao Python

- A aprovação exige validação independente. Respostas do provedor que escreveu o
  código são recusadas. Falhas passageiras do validador usam o limite de recomeços
  da tarefa.
- A análise só trata ponto como fim de frase quando seguido de espaço em branco
  ou do fim do texto, preservando nomes como `src/app.module.ts`.
- O plano do modelo chega ao executor. No Python ele se perdia.
- Relatório do executor e veredito vêm em JSON com esquema, não extraídos por regex.
- Projeto sem README não é reprovado por isso; no Python ele nunca concluía.
- Projeto sem suíte de testes não é reprovado por isso, e a mera existência da pasta
  `tests` não vale como aprovação: o validador julga.
- Suíte de subpasta roda mesmo quando a raiz também tem uma, se for de outra tecnologia.
- A comparação usa os nomes dos testes que falharam quando o formato é reconhecido.
  `cargo test` roda com `--no-fail-fast` para coletar falhas de todos os alvos.
- A revisão de documentação só confere os links dos `.md` alterados.

- Trabalho commitado pelo executor aparece nos arquivos alterados (issue #30). Se o
  histórico for reescrito ou a branch mudar, o resultado traz um aviso.
- Nomes de arquivo com acento são reconhecidos. O Python recebe o nome escapado pelo git.
- `task list` e `task status` só leem no Rust. `orchestrator_status` pode avançar a fila.
  `task status --json` e a resposta MCP em formato legado ou com `details: true`
  mostram `chain` e `current_stage`; `task status --text` mostra o estado e a
  tentativa de cada estágio.
- Cada subtarefa tem sua própria linha em `agent_runs`. O estágio abre uma execução
  lógica do runtime antes de começar; quando há chamada de modelo, ela assume essa
  linha e grava o resultado ao fim. Execuções puramente internas não contam como
  execuções de modelo.
- Ao verificar se uma dependência está `DONE`, o Rust segue a cadeia de substituições
  até a tentativa mais recente, sem alterar a dependência registrada originalmente.
- As regras por arquivo dão prioridade a globs que casam com caminhos conhecidos do
  pedido, dos requisitos, do plano ou das alterações. Os prompts também listam, dentro
  do limite de contexto, regras por arquivo não selecionadas para leitura antes de
  editar um caminho correspondente.
- A memória não considera apenas extensão de arquivo ou verbo genérico como sinal de
  relevância. Os bloqueios vêm antes dos detalhes que podem ser cortados pelo limite
  de contexto.
- O Python pode ler a fila do Rust, mas não respeita suas travas. Não execute os dois
  runtimes simultaneamente no mesmo projeto. A tarefa iniciada pela fila herda o
  ambiente do processo que a iniciou.
- Estado, gravação e evento de uma transição ficam na mesma transação do SQLite.

## Engine Server HTTP local

Use `orchestrator-runtime-rs server --workspace <projeto> --port 0` para deixar o sistema escolher a porta. Repita `--workspace` para servir mais de um projeto. Sem a opção, vale o projeto atual; sem `--port`, a porta é 8766. O servidor escuta somente em loopback IPv4 e imprime o endereço, sem credenciais. `--pipe` está reservado.

- `GET /v1/engine` informa o handshake e os totais de atividade sem autenticação. Ao contrário do Python, `running_by_workspace` só aparece com credencial: o token de projeto mostra apenas o próprio projeto e o token de controle mostra todos. Credencial inválida retorna 403.
- `GET /v1/workspaces`, `GET /v1/tasks`, `GET /v1/tasks/{id}`, `GET /v1/tasks/{id}/result` e `GET /v1/events?since_sequence=<posição>` exigem `Authorization: Bearer <credencial>` e `X-Orchestrator-Workspace`. Consultas não avançam a fila.
- `POST /v1/tasks` exige as mesmas credenciais das consultas de tarefas. Responde 202 com a tarefa registrada, que roda em processo próprio ou entra na fila FIFO do projeto. O JSON aceita `objective` (1 a 100.000 caracteres, não apenas espaços), `planner`, `executor`, `validator`, `maximum_iterations` (mínimo 1) e `maximum_duration_seconds` (mínimo 60). `scope` aceita uma lista de caminhos relativos ao projeto, por exemplo `["src/auth", "docs"]`. `profile` e `dry_run` só aceitam os padrões `"balanced"` e `false`.
- JSON malformado retorna 400 e campo inválido retorna 422. O Rust não converte strings em números nem trata zero como pedido do valor padrão. Sem configuração do ai-host, a criação retorna 503 sem gravar tarefa. Se o início falhar após o registro, retorna 500 `task_start_failed` com `task_id`: consulte esse ID antes de tentar novamente, pois o POST não deduplica pedidos e a fila pode recuperar a tarefa.
- `POST /v1/tasks/{id}/cancel` exige a credencial do projeto e responde 200 com a tarefa. `reason` precisa ser texto; outro tipo retorna 422. Ausente, `null` ou vazio usa o motivo padrão. Um ID inexistente ou de outro projeto retorna 404. Se a tarefa já terminou, mantém o estado e registra o pedido de cancelamento.
- `POST /v1/workspaces` registra um projeto por caminho absoluto no campo JSON `path`. `POST /v1/shutdown` pede encerramento e retorna 409 enquanto houver trabalho ativo. Ambos exigem `X-Orchestrator-Control-Token`. `pending` inclui operações de escrita de tarefas em andamento e tarefas enfileiradas aguardando o executor do projeto ou uma vaga no teto global. Durante a admissão, uma tarefa pode ser contada tanto em `pending` quanto em `running_global`.

No shutdown, se nenhuma tarefa estiver ativa e restar fila, o 202 inclui `queued_tasks` e `warning`. O servidor tenta iniciar cada tarefa pronta no máximo uma vez durante as tentativas de parada. As que não iniciarem continuam gravadas para o próximo `run` ou `orchestrator_status`.

As credenciais ficam em `.orchestrator/runtime/engine-server.json`, uma por projeto, e `engine-server-control.json`, somente no primeiro projeto. Os arquivos são removidos no encerramento normal. Se um arquivo antigo do Python apontar para um PID reutilizado por outro programa, confirme que nenhum Engine Server atende o projeto e apague apenas `.orchestrator/runtime/engine-server.json` desse projeto.

O primeiro projeto fornece a política `engine_server_idle_timeout_seconds`: o padrão é 1800; um valor negativo desliga a parada por ociosidade. A atividade no banco é amostrada em intervalos de 100 ms a 5 s, conforme o prazo configurado. Um WebSocket aberto conta como atividade, mas não bloqueia o shutdown explícito.

Se `accept` retorna um erro inesperado, o servidor registra um aviso no stderr
com o código do sistema e tenta de novo. Ele só encerra com erro se a sequência
persistir por cinco segundos sem uma conexão aceita nem `WouldBlock`. Um pedido
de parada continua sendo atendido durante as tentativas.

O servidor usa `httparse` com `std::net` e fecha a conexão após uma requisição. Limita o cabeçalho a 16 KiB e 64 campos, a leitura a 10 segundos e o corpo a 64 KiB (2 MiB apenas em `POST /v1/tasks`). Acima de 64 conexões simultâneas, responde 503 `too_many_connections`.

O primeiro projeto fornece a política `engine_server_global_max_parallel_tasks`: padrão 4, mínimo 1. `GET /v1/engine` anuncia o valor em `activity.global_limit`. O teto soma as tarefas em execução ou iniciando em todos os projetos atendidos, inclusive as iniciadas pela CLI ou pelo MCP. Um `run` pedido diretamente pela CLI ou pelo MCP não é barrado pelo teto, mas continua sujeito à fila do próprio projeto.

Quando o teto está atingido, um POST para um projeto livre responde 202 com a tarefa em `QUEUED` e um motivo `global_limit`; se o próprio projeto estiver ocupado, o motivo continua sendo `workspace_busy`. O servidor distribui as vagas em rodízio entre os projetos e preserva a ordem de chegada dentro de cada um. Os executores deixam o despacho para o servidor enquanto ele estiver vivo e cuidar das filas. Sem um servidor que cuide delas, os executores voltam a avançá-las e o teto não se aplica. Se o servidor e todos os executores forem mortos, a fila gravada pode ser retomada por um novo servidor, `run` ou `orchestrator_status`.

**Outras diferenças em relação ao Python:** o `Host` deve indicar loopback ou `localhost` com a porta do servidor; `Origin`, quando presente, é validado por inteiro em todas as rotas; `POST` exige `Content-Type: application/json`, exceto no shutdown, que não interpreta o corpo e continua exigindo a credencial de controle; e o registro exige caminho absoluto e credencial de controle. A trava de projeto é respeitada pelas instâncias Rust, mas não por um servidor Python iniciado depois.

### Eventos ao vivo por WebSocket

Na mesma porta do HTTP, faça upgrade de `GET /v1/events?since_sequence=N` com as mesmas credenciais da consulta HTTP de eventos. O servidor reproduz os eventos após `N`, em lotes internos de até 500, e continua enviando os novos. Cada mensagem de texto contém um evento JSON do projeto autenticado, com a mesma ocultação de segredos da consulta HTTP. Para retomar, use o último `sequence` recebido.

Antes do upgrade, `Host`, `Origin` ou credencial recusados retornam 403; um handshake malformado ou cursor inválido retorna 400; outra versão do protocolo retorna 426 com `Sec-WebSocket-Version: 13`. O limite de 16 sessões é separado do limite HTTP: sem vaga, o servidor retorna 503 `too_many_websockets`.

O servidor ignora o conteúdo das mensagens do cliente e limita mensagens e quadros recebidos a 64 KiB (close 1009 se excedido). Clientes precisam responder aos pings. Se a escrita exceder 10 segundos ou o pong não chegar, a conexão é encerrada e pode ser retomada pelo cursor. Banco ocupado ou travado é tratado como espera, sem perder o cursor nem deixar de processar pings e fechamento. Outros erros no banco encerram apenas a sessão afetada (1011); shutdown ou Ctrl+C envia close 1001 sem esperar a confirmação.

## Situação

Base de comparação: runtime Python 0.4.89. O Rust recusa bancos anteriores à
0.4.88. Rode `orchestrator update` na pasta do projeto para aplicar as migrações
na atualização da versão do workspace. Se o projeto já estiver atualizado,
siga o procedimento manual em [Solução de problemas](../docs/troubleshooting.md).
A conversão ainda requer Python 3.11 ou superior.

| Parte | Situação |
|---|---|
| Estados, modelos, tarefas e eventos no SQLite | pronto |
| Arquivos alterados | pronto |
| Cliente do ai-host, ferramentas e laço de um agente | pronto, testado contra servidor simulado |
| `task list`, `logs`, `artifacts` | pronto |
| Planejar, desenvolver, testar, validar e corrigir: `run` e `resume` | pronto, testado contra servidor simulado |
| Eventos com sequência e Runs (0.4.87) | pronto |
| Cadeia de estágios em `subtasks` (0.4.88) | Paridade para conclusão, correção, cancelamento e falha, com e sem roteiro; no Rust, avisos de abertura também aparecem no resultado. Subtarefas paralelas em worktrees ainda faltam |
| Engine Server (0.4.89) | HTTP multiworkspace com criação, cancelamento, registro, replay e transmissão ao vivo por WebSocket, shutdown, teto global e rodízio de filas por projeto |
| Teste com o ai-host real | usado no Windows nas rodadas deste repositório |
| Skills, regras e agentes do projeto nos prompts | Implementado; exclusões de globs e limite em bytes cobertos por testes de prompt. Skills globais do usuário não são consultadas |
| Aprendizado na memória | implementado |
| Execução paralela | falta |
| Segundo plano, `task status`, `task result`, `health` | pronto |
| Servidor MCP | 13 ferramentas por stdio, com espera cancelável e cursor em `orchestrator_status`; HTTP, notificações de progresso, recursos, prompts e sessões ainda não implementados |
| Retomada de tarefa interrompida | Implementada; execução de modelo interrompida fica `failed` com motivo, sem alterar o fechamento das execuções internas |
| Acompanhamento ao vivo: `task watch` | pronto |
| Fila FIFO por projeto | pronto; execução paralela por escopo fora do escopo |
| Troca em `bin/orchestrator.js` | pronto, sem fallback para Python; expõe `health` e `agents`, e usa `identity` em `version --json` |
| Distribuição do binário | Fontes e manifesto no pacote; instalação por download verificado, `--build` ou `--from`. Preparação local da release disponível; ainda falta publicar os binários. Eles não têm assinatura digital. |
| CLI legada sem paridade | `task create`, `task run`, MCP HTTP, `mcp status`, `mcp doctor` e `cursor configure`, `verify`, `print-config` saem com código 5 |

## Verificação

```sh
cargo test
cargo clippy --all-targets
pip install -e ../runtime && python parity/check.py   # compara com o Python
```

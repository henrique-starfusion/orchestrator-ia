---
name: codex
description: Delegar trabalho ao Codex CLI da OpenAI de forma nao interativa e segura. Use quando Claude ou Cursor precisar chamar Codex para desenvolvimento de aplicacoes, analise de codigo, implementacao escopada, revisao, testes, documentacao, automacao, uso de imagens como contexto visual ou criacao de scripts/artefatos para geracao de imagens.
---

# Codex CLI como agente auxiliar

Use esta skill quando Claude ou Cursor precisar usar Codex como segundo agente, consultor ou executor com permissao de escrita no workspace. A forma padrao e nao interativa: `codex exec` para tarefas de analise ou implementacao, e `codex review` ou `codex exec review` para revisao de codigo.

Versao local verificada em 12/07/2026: `codex-cli 0.144.1`. Antes de usar em outra sessao, confirme com:

```bash
codex --version
codex --help
codex exec --help
```

## Regra de decisao rapida

Use Codex quando ele puder agregar valor real:

- consultoria tecnica, revisao adversarial ou consenso sobre abordagem;
- exploracao paralela de codigo, riscos, testes ou arquitetura;
- implementacao escopada, refactor, correcao e escrita de codigo em arquivos bem definidos;
- geracao de scripts, fixtures, docs, testes, planos e artefatos de app;
- leitura de screenshots, mocks ou referencias visuais com `--image`;
- criacao de scripts ou fluxos para gerar/editar imagens por API/ferramenta configurada.

Nao use Codex quando:

- a tarefa e trivial e Claude ja tem contexto suficiente;
- seria necessario rodar fluxo interativo (`codex` puro, `codex resume`, `codex app`);
- a tarefa exige credenciais, secrets, bypass de sandbox ou acesso amplo sem autorizacao;
- outro agente ja esta editando os mesmos arquivos.

## Politica segura Claude/Cursor -> Codex

- Padrao de analise/review sem edicao: `codex exec -s read-only -C "<repo>" "<prompt>"`.
- Padrao de implementacao/edicao: `codex exec -s workspace-write -C "<repo>" "<prompt>"`. Use sempre que Claude delegar ao Codex escrever codigo, refatorar, corrigir, criar testes, docs, scripts, assets ou configuracao.
- Revisao: `codex review --uncommitted`, `codex review --base <branch>`, `codex exec review --uncommitted` ou `codex exec review --base <branch>`.
- Modelo por chamada: use `-m <modelo>` apenas quando custo/capacidade justificar. Nao grave modelo fixo nesta skill.
- Web atual: use `--search` quando a tarefa depender de documentacao ou contexto recente.
- Saida estruturada: use `--json`, `--output-schema <file>` e/ou `-o <file>` quando Claude precisar consumir o resultado automaticamente.
- Full write significa `workspace-write`, nao `danger-full-access`. Nunca use `-s danger-full-access`, `--dangerously-bypass-approvals-and-sandbox`, `--dangerously-bypass-hook-trust`, `--ignore-rules` ou `--ignore-user-config` salvo ordem explicita do usuario e ambiente controlado.
- Nunca envie secrets no prompt. Se Codex precisar de credencial, ele deve checar a existencia da env var sem imprimir valor.
- Sempre trate a resposta como contribuicao de outro agente ou executor: revisar diff, validar e aceitar apenas o que estiver correto.

## Desenvolvimento de aplicacoes

### Analise read-only

```bash
codex exec -s read-only -C "D:/StarFusion/bootstrap-agents" "Analise <tema>. Nao edite arquivos. Use AGENTS.md, CLAUDE.md e CodeGraph quando .codegraph/ existir. Responda com achados, riscos e proximos passos."
```

### Plano de implementacao

```bash
codex exec -s read-only -C "D:/StarFusion/bootstrap-agents" "Crie um plano para <objetivo>. Nao edite arquivos. Inclua escopo, riscos, testes e ordem recomendada."
```

### Implementacao escopada

```bash
codex exec -s workspace-write -C "D:/StarFusion/bootstrap-agents" "Implemente <objetivo>. Pode editar arquivos do workspace. Preserve padroes do repo. Rode <validacao>. No final, resuma diff, testes e riscos."
```

### Revisao adversarial

```bash
codex review --uncommitted "Priorize bugs, regressao, seguranca, concorrencia, testes faltantes e compatibilidade com AGENTS.md."
```

### Saida automatizavel

```bash
codex exec --json -s read-only -C "D:/StarFusion/bootstrap-agents" "Liste riscos tecnicos do modulo <x>."
codex exec -s read-only -C "D:/StarFusion/bootstrap-agents" --output-schema ".codex/schemas/risk-report.schema.json" -o ".codex/out/risk-report.json" "Extraia riscos do modulo <x>."
```

## Uso com imagens e geracao de imagens

O CLI local tem `-i, --image <FILE>` para anexar imagens ao prompt inicial. Isso serve para screenshots, mocks, referencias visuais, bugs de UI e assets existentes:

```bash
codex exec -s read-only -C "D:/StarFusion/bootstrap-agents" -i "C:/path/diagrama.png" "Analise o diagrama e compare com o mapa de componentes em docs/arquitetura.md."
```

Para geracao de imagens, seja explicito sobre o tipo de saida:

- SVG, CSS, canvas, placeholders, sprites simples ou assets gerados por codigo: Codex pode criar os arquivos diretamente no repo com `workspace-write`.
- Imagem bitmap por IA: Codex CLI nao deve prometer geracao nativa apenas por existir `--image`; `--image` anexa entrada visual. Para gerar bitmap por IA, peca a Codex para criar ou executar um script usando a API/ferramenta configurada, somente se houver autorizacao de custo e credenciais via env var.
- Edicao de imagem existente: anexe a referencia com `-i` e peca um script/fluxo com caminho de entrada e saida. Se a edicao exigir modelo generativo, usar API/ferramenta de imagem configurada.

Exemplo para criar script de imagem por API sem vazar credenciais:

```bash
codex exec -s workspace-write -C "D:/StarFusion/bootstrap-agents" "Crie scripts/generate-image.ts para gerar <asset> com a API de imagens da OpenAI. Use OPENAI_API_KEY somente via env var, nao imprima secrets, salve em assets/generated/<nome>.png, inclua README curto e nao execute se a env var nao existir."
```

Antes de hardcodar modelo ou endpoint de imagem, consulte documentacao oficial atual. A referencia desta skill aponta para Image API e Responses API com ferramenta `image_generation`.

## Prompt minimo para chamar Codex

Inclua sempre:

- objetivo e resultado esperado;
- que Codex pode editar com `workspace-write`, salvo quando o pedido for explicitamente read-only;
- arquivos, camada, modulo ou pasta permitidos;
- regras do repo (`AGENTS.md`, `CLAUDE.md`, rules/skills e CodeGraph quando existir);
- comandos de validacao esperados;
- formato de resposta;
- restricoes de seguranca, custo, credenciais e escopo.

## Comandos do Codex

Todos os comandos e subcomandos locais verificados estao resumidos em [`reference.md`](reference.md). Para Claude, os comandos recomendados sao:

- `codex exec` para analise, implementacao, testes, docs e automacao;
- `codex review` ou `codex exec review` para revisar diff;
- `codex doctor --summary --ascii` para diagnostico local quando Codex falhar;
- `codex mcp list` para inspecionar MCPs, sem alterar configuracao;
- `codex --help` e `codex <comando> --help` para confirmar flags na versao instalada.

Os demais comandos (`login`, `logout`, `plugin`, `update`, `app`, `resume`, `fork`, `cloud`, servidores e comandos experimentais) devem ser tratados como administrativos, interativos ou destrutivos. Use apenas se o usuario pedir explicitamente.

## Falhas e cotas

Se Codex retornar erro de autenticacao, cota, credito, plugin, MCP ou permissao, pare e informe o usuario. Nao tente contornar por outro provider, bypass de sandbox, coleta de credenciais ou alteracao de configuracao global sem pedido explicito.

## Interoperabilidade

- Claude -> Codex: esta skill.
- Codex -> Claude: [`../claude-cli/SKILL.md`](../claude-cli/SKILL.md).
- Configuracao local do Codex neste repo: `.codex/config.toml`, `.codex/hooks.json` e prompts em `.codex/prompts/`.

<!-- verificar com o dono: a versao anterior desta secao apontava para
`.agents/skills/claude-cli/SKILL.md`, `.codex/scripts/claude-readonly.ps1`,
`.cursor/README.md`, `.cursor/skills/claude-cli/SKILL.md` e
`.cursor/skills/codex/SKILL.md`. Nenhum desses caminhos existe neste
repositorio (nao ha `.agents/`, `.codex/scripts/` nem `.cursor/skills/`), entao
foram substituidos pelos caminhos reais. Confirmar se o fluxo Cursor -> Codex
deve ser reconstruido em algum lugar. -->

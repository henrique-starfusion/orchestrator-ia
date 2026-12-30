'use strict';

const { spawn } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const packageRoot = path.resolve(__dirname, '..');
const runtimeCommands = new Set(['run', 'task', 'resume', 'cancel', 'server', 'mcp', 'cursor', 'agents', 'health']);
const alternatives = new Map([
  ['task create', 'orchestrator run --background --prompt "..." (já inicia a tarefa)'],
  ['task run', 'orchestrator task resume <id> (para tarefa parada ou interrompida)'],
  ['mcp serve --transport http', 'orchestrator mcp serve (stdio)'],
  ['mcp status', 'orchestrator health'],
  ['mcp doctor', 'orchestrator health'],
  ['cursor configure', 'orchestrator install ou update para configurar o MCP do projeto'],
  ['cursor verify', ''],
  ['cursor print-config', ''],
]);

function fail(code, message) {
  console.error(`[ERRO] ${message}`);
  process.exitCode = code;
}

function isType(file, predicate) {
  try { return predicate(fs.statSync(file)); } catch (_) { return false; }
}

const runtimeName = `orchestrator-runtime-rs${process.platform === 'win32' ? '.exe' : ''}`;
const runtimeSource = path.join(packageRoot, 'runtime-rs');

function installedRuntimePath() {
  return path.join(os.homedir(), '.orchestrator-ia', 'bin', runtimeName);
}

function runtimeCandidates() {
  const override = process.env.ORCHESTRATOR_RUNTIME_BIN;
  return override ? [path.resolve(override)] : [
    path.join(runtimeSource, 'target', 'release', runtimeName),
    installedRuntimePath(),
  ];
}

function locateRuntime(candidates = runtimeCandidates()) {
  return candidates.find((candidate) => isType(candidate, (stat) => stat.isFile()));
}

function findRuntime() {
  const candidates = runtimeCandidates();
  const bin = locateRuntime(candidates);
  if (!bin) fail(4, `Runtime Rust não encontrado. ${process.env.ORCHESTRATOR_RUNTIME_BIN ? 'ORCHESTRATOR_RUNTIME_BIN: ' : 'Locais procurados: '}${candidates.join(', ')}. Execute orchestrator runtime install. No clone, também pode executar cargo build --release em runtime-rs.`);
  return bin;
}

function launch(bin, args, cwd, capture = false) {
  return new Promise((resolve) => {
    const signals = process.platform === 'win32' ? ['SIGINT', 'SIGBREAK'] : ['SIGINT', 'SIGTERM', 'SIGHUP'];
    const handlers = new Map();
    let child;
    const finish = (result) => {
      for (const [signal, handler] of handlers) process.removeListener(signal, handler);
      resolve(result);
    };
    for (const signal of signals) {
      const handler = () => {
        // Windows delivers Ctrl+C to both processes through the shared console.
        // child.kill('SIGINT') there would terminate Rust without cleanup.
        if (process.platform !== 'win32') child?.kill(signal);
      };
      handlers.set(signal, handler);
      process.on(signal, handler);
    }
    try {
      child = spawn(bin, args, {
        cwd, shell: false, windowsHide: false,
        stdio: capture ? ['ignore', 'pipe', 'inherit'] : 'inherit',
      });
    } catch (error) {
      finish({ error });
      return;
    }
    let stdout = '';
    if (capture) {
      child.stdout.setEncoding('utf8');
      child.stdout.on('data', (chunk) => { stdout += chunk; });
    }
    child.once('error', (error) => finish({ error }));
    child.once('close', (code, signal) => finish({
      code: code ?? (signal ? 128 + os.constants.signals[signal] : 1), stdout,
    }));
  });
}

async function printRuntimeVersion(version) {
  const bin = findRuntime();
  if (!bin) return;
  const result = await launch(bin, ['identity'], process.cwd(), true);
  if (result.error || result.code !== 0) {
    fail(1, `Falha ao consultar a identidade do runtime Rust: ${result.error?.message ?? `código ${result.code}`}`);
    return;
  }
  try {
    const { runtime_version, code_fingerprint } = JSON.parse(result.stdout);
    if (typeof runtime_version !== 'string' || !runtime_version || typeof code_fingerprint !== 'string' || !code_fingerprint) {
      throw new Error('runtime_version ou code_fingerprint ausente');
    }
    console.log(JSON.stringify({ version, code_fingerprint, runtime_version }));
  } catch (error) {
    fail(1, `Identidade inválida do runtime Rust: ${error.message}`);
  }
}

const valueOptions = {
  run: ['--prompt', '--profile', '--max-iterations', '--timeout', '--planner', '--executor', '--validator', '--manager-provider', '--loop', '--scope'],
  'task create': ['--prompt', '--profile', '--max-iterations', '--timeout', '--planner', '--executor', '--validator'],
  'task run': ['--manager-provider'],
  'task resume': ['--message', '--planner', '--executor', '--validator'],
  'task list': ['--limit'],
  'task watch': ['--interval', '--timeout'],
  server: ['--workspace', '--port'],
  'mcp serve': ['--transport', '--host', '--port'],
  'cursor configure': ['--transport', '--url', '--command'],
  'cursor print-config': ['--transport', '--url'],
};

function tokenize(args, values) {
  const tokens = [];
  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i];
    if (arg === '--') {
      tokens.push({ raw: args.slice(i) });
      break;
    }
    if (!arg.startsWith('-')) {
      tokens.push({ raw: [arg] });
      continue;
    }
    const eq = arg.indexOf('=');
    const name = eq < 0 ? arg : arg.slice(0, eq);
    const raw = [arg];
    if (eq < 0 && values.has(name) && i + 1 < args.length) raw.push(args[++i]);
    tokens.push({ name, raw, value: eq < 0 ? raw[1] : arg.slice(eq + 1), inline: eq >= 0 });
  }
  return tokens;
}

async function runRuntime({ command, runtimeArgs }) {
  const args = [...runtimeArgs];
  if (command === 'resume' || command === 'cancel') {
    args.unshift(command);
    command = 'task';
  }
  const hasAction = ['task', 'mcp', 'cursor'].includes(command) && args[0] && !args[0].startsWith('-');
  const action = hasAction ? args.shift() : undefined;
  const key = action ? `${command} ${action}` : command;
  const tokens = tokenize(args, new Set(['--project', '-ProjectPath', ...(valueOptions[key] || [])]));
  const transport = tokens.find((token) => token.name === '--transport');
  const unavailable = key === 'mcp serve' && transport?.value === 'http' ? 'mcp serve --transport http' : key;
  if (alternatives.has(unavailable)) {
    const alternative = alternatives.get(unavailable);
    fail(5, `${unavailable} ainda não está disponível no runtime em Rust.${alternative ? ` Alternativa: ${alternative}.` : ''}`);
    if (tokens.some((token) => token.name === '--json' && !token.inline)) {
      console.log(JSON.stringify({ error: 'not_available', command: unavailable }));
    }
    return;
  }
  if ((command === 'mcp' && action && action !== 'serve') || command === 'cursor') {
    fail(2, `Comando desconhecido: ${key}. Consulte orchestrator --help.`);
    return;
  }
  const refusal = {
    run: ['--quiet', '--dry-run', '--scope', '--loop', '--fake-agents', '--manager-provider'],
    'task resume': ['--fake-agents'],
    'mcp serve': ['--fake-agents', '--host', '--port'],
    agents: ['--text'],
  }[key] || [];
  let project = process.cwd();
  const forwarded = key === 'task cancel' || key === 'task resume' ? [action] : [command];
  if (action && !['task cancel', 'task resume', 'mcp serve'].includes(key)) forwarded.push(action);
  const agentAlias = command === 'agents' && ['list', 'ls'].includes(args[0]);
  for (const [index, token] of tokens.entries()) {
    const { name, value, raw, inline } = token;
    if (refusal.includes(name)
        || (key === 'run' && name === '--profile' && value !== 'balanced')
        || (key === 'mcp serve' && name === '--transport' && value !== 'stdio')) {
      fail(2, `Opção ${name} não suportada pelo runtime em Rust para ${key}.`);
      return;
    }
    if ((key === 'run' && (name === '--profile' || (name === '--verbose' && !inline)))
        || (key === 'mcp serve' && name === '--transport')
        || (command === 'agents' && ((name === '--json' && !inline) || (agentAlias && index === 0)))) continue;
    if (name === '--project' || name === '-ProjectPath') {
      if (value === '' && key === 'mcp serve' && name === '--project') {
        console.error('[AVISO] --project vazio em mcp serve; usando o diretório atual.');
      } else if (!value) {
        fail(2, `Opção ${name} requer um diretório.`);
        return;
      }
      project = path.resolve(value);
      if (command !== 'agents' && command !== 'server') {
        if (inline) forwarded.push(`--project=${project}`);
        else forwarded.push('--project', project);
      }
    } else {
      forwarded.push(...raw);
    }
  }
  const bin = findRuntime();
  if (!bin) return;
  if (!isType(project, (stat) => stat.isDirectory())) {
    fail(2, `Projeto não encontrado: ${project}`);
    return;
  }
  console.error(`[orchestrator] runtime: ${bin}`);
  console.error(`[orchestrator] projeto: ${project}`);
  console.error(`[orchestrator] comando: ${key}`);
  const result = await launch(bin, forwarded, project);
  if (result.error) fail(1, `Falha ao iniciar o runtime Rust: ${result.error.message}`);
  else process.exitCode = result.code;
}

module.exports = {
  runtimeCommands, runRuntime, printRuntimeVersion,
  runtimeName, runtimeSource, installedRuntimePath, locateRuntime, findRuntime, launch, fail,
};

#!/usr/bin/env node
'use strict';

/**
 * CLI @starfusion/orchestrator
 *   Instalador  → PowerShell (Install-Orchestrator.ps1)
 *   Runtime     → Rust (orchestrator-runtime-rs)
 */

const { spawnSync } = require('child_process');
const fs = require('fs');
const path = require('path');
const os = require('os');

const packageRoot = path.resolve(__dirname, '..');
const installScript = path.join(packageRoot, 'scripts', 'Install-Orchestrator.ps1');
const { runtimeCommands, runRuntime, printRuntimeVersion } = require('./runtime');

function printHelp() {
  const help = `
@starfusion/orchestrator — Orquestrador IA Multiagente (StarFusion)

Installer:
  orchestrator init|update|verify|repair|uninstall|status|analyze
  orchestrator global-tools          # opt-in: MCPs/plugins/skills no perfil
  orchestrator route|dispatch        # roteamento / despacho unico
  orchestrator legacy scan|cleanup|status|restore
  (install/update atualizam CLIs de agentes por padrão; opt-out: --skip-agent-updates)
  (update no pacote propaga para projetos registrados; opt-out: --no-propagate; --discover)

Disponível no runtime em Rust:
  orchestrator run --prompt "..."
  orchestrator task list|status|result|logs|artifacts|watch|cancel|resume
  orchestrator resume|cancel <id>   # atalhos para task resume e task cancel
  orchestrator server [--workspace <path>] [--port <n>]
  orchestrator mcp serve [--transport stdio]
  orchestrator agents [--json]
  orchestrator health
  orchestrator runtime install [--download | --build | --from <arquivo>]
  orchestrator runtime status
  orchestrator version [--json]   # versão + fingerprint (detecta MCP stale)

Ainda não disponível no runtime em Rust:
  orchestrator task create|run
  orchestrator mcp serve --transport http
  orchestrator mcp status|doctor
  orchestrator cursor configure|verify|print-config

Exemplos:
  orchestrator init
  orchestrator legacy cleanup --legacy-cleanup-mode safe
  orchestrator mcp serve
  orchestrator run --prompt "Crie modulo soma com testes e docs"
`.trim();
  console.log(help);
}

function printVersion(asJson) {
  const versionPath = path.join(packageRoot, 'VERSION');
  let version = '0.0.0';
  try {
    version = fs.readFileSync(versionPath, 'utf8').trim();
  } catch (_) {
    try {
      version = require(path.join(packageRoot, 'package.json')).version;
    } catch (_) { /* keep default */ }
  }
  if (!asJson) {
    console.log(version);
    return;
  }
  return printRuntimeVersion(version);
}

function mapCommand(raw) {
  if (!raw || raw === 'init' || raw === 'i') return 'install';
  if (raw === 'upgrade') return 'update';
  return raw;
}

function parseArgs(argv) {
  const out = {
    command: 'install',
    projectPath: process.cwd(),
    passthrough: [],
    runtimeArgs: [],
    help: false,
    versionJson: false,
    raw: [...argv],
  };

  const args = [...argv];
  if (args.length === 0) {
    out.command = 'install';
    return out;
  }

  const first = args[0];
  if (first === '-h' || first === '--help' || first === 'help') {
    out.help = true;
    return out;
  }

  if (first === '-V' || first === '--version' || first === 'version') {
    out.command = 'version';
    args.shift();
    out.versionJson = args.slice(0, args.includes('--') ? args.indexOf('--') : args.length).includes('--json');
    return out;
  }

  const known = new Set([
    'init', 'i', 'install', 'verify', 'update', 'upgrade', 'repair', 'uninstall',
    'status', 'analyze', 'skills', 'global-tools', 'route', 'dispatch', 'legacy',
    'run', 'task', 'resume', 'cancel', 'server', 'tools', 'mcp', 'cursor', 'agents', 'health', 'version', 'runtime',
  ]);

  if (known.has(first) || !first.startsWith('-')) {
    out.command = mapCommand(first);
    args.shift();
  }

  // legacy <scan|cleanup|status|restore>
  if (out.command === 'legacy' && args.length > 0 && !args[0].startsWith('-')) {
    const action = args.shift();
    out.passthrough.push('-LegacyAction', action);
  }

  // 0.4.68 — skills <list|install> [<pacote>]; sem ação = listar o registry.
  if (out.command === 'skills' && args.length > 0 && !args[0].startsWith('-')) {
    out.passthrough.push('-SkillAction', args.shift());
    if (args.length > 0 && !args[0].startsWith('-')) {
      out.passthrough.push('-SkillPack', args.shift());
    }
  }

  if (out.command === 'runtime' || runtimeCommands.has(out.command)) {
    out.runtimeArgs = args;
    return out;
  }

  for (let i = 0; i < args.length; i += 1) {
    const a = args[i];
    // The wrapper always supplies PowerShell host and installer
    // non-interactive switches. Treat the public flag as idempotent instead of
    // binding Install-Orchestrator.ps1's switch twice.
    if (a === '--non-interactive' || a === '-NonInteractive') {
      continue;
    }
    if (a === '-h' || a === '--help') {
      out.help = true;
      continue;
    }
    if (a === '--project' || a === '-ProjectPath' || a === '-Project') {
      out.projectPath = path.resolve(args[i + 1] || process.cwd());
      i += 1;
      continue;
    }
    if (a.startsWith('--project=')) {
      out.projectPath = path.resolve(a.slice('--project='.length));
      continue;
    }

    const valueFlags = {
      '--task-class': '-TaskClass',
      '-TaskClass': '-TaskClass',
      '--prompt': '-Prompt',
      '-Prompt': '-Prompt',
      '--client': '-Client',
      '-Client': '-Client',
      '--cursor-transport': '-CursorTransport',
      '--cursor-mcp-url': '-CursorMcpUrl',
      '--cursor-mcp-scope': '-CursorMcpScope',
      '--legacy-cleanup-mode': '-LegacyCleanupMode',
      '--backup': '-LegacyBackupId',
      '--legacy-backup': '-LegacyBackupId',
    };

    if (valueFlags[a]) {
      const val = args[i + 1];
      if (val !== undefined) {
        out.passthrough.push(valueFlags[a], val);
        i += 1;
      }
      continue;
    }

    if (a.startsWith('--task-class=')) {
      out.passthrough.push('-TaskClass', a.slice('--task-class='.length));
      continue;
    }
    if (a.startsWith('--prompt=')) {
      out.passthrough.push('-Prompt', a.slice('--prompt='.length));
      continue;
    }
    if (a.startsWith('--client=')) {
      out.passthrough.push('-Client', a.slice('--client='.length));
      continue;
    }

    const flagMap = {
      '--dry-run': '-DryRun',
      '--force': '-Force',
      '--update-agents': '-UpdateAgents',
      '--skip-agent-updates': '-SkipAgentUpdates',
      '--no-propagate': '-NoPropagate',
      '--discover': '-Discover',
      '--install-missing-agents': '-InstallMissingAgents',
      '--skip-agent-probes': '-SkipAgentProbes',
      '--skip-tools': '-SkipTools',
      '--refresh-tools': '-RefreshTools',
      '--init-tools': '-InitTools',
      '--skip-tool-init': '-SkipToolInit',
      '--skip-global-tools': '-SkipGlobalTools',
      '--global-tools': '-InstallGlobalTools',
      '--install-global-tools': '-InstallGlobalTools',
      '--configure-mcps': '-ConfigureMcps',
      '--configure-cursor': '-ConfigureCursor',
      '--configure-cursor-mcp': '-ConfigureCursorMcp',
      '--skip-cursor': '-SkipCursor',
      '--run-smoke-test': '-RunSmokeTest',
      '--run-project-tests': '-RunProjectTests',
      '--legacy-cleanup': '-LegacyCleanup',
      '--skip-legacy-cleanup': '-SkipLegacyCleanup',
      '--keep-legacy-backup': '-KeepLegacyBackup',
      '--verbose': '-Verbose',
      '--json': '-Json',
      '--print-only': '-PrintOnly',
    };

    if (flagMap[a]) {
      out.passthrough.push(flagMap[a]);
      continue;
    }

    if (a.startsWith('-')) {
      out.passthrough.push(a);
      continue;
    }

    out.passthrough.push(a);
  }

  return out;
}

function findPowerShell() {
  // bug-058: shells de agente chegam com PATH sem System32 — "powershell.exe"
  // nu não resolve e o wrapper morria sem alternativa. Caminhos absolutos de
  // sistema entram como fallback (Sysnative cobre processo 32-bit em SO 64).
  const sysRoot = process.env.SystemRoot || process.env.windir || 'C:\\Windows';
  const candidates = process.platform === 'win32'
    ? [
        'powershell.exe',
        'pwsh.exe',
        path.join(sysRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe'),
        path.join(sysRoot, 'Sysnative', 'WindowsPowerShell', 'v1.0', 'powershell.exe'),
      ]
    : ['pwsh', 'powershell'];

  for (const name of candidates) {
    const probe = spawnSync(name, ['-NoProfile', '-Command', '$PSVersionTable.PSVersion.ToString()'], {
      encoding: 'utf8',
      windowsHide: true,
    });
    if (probe.status === 0) return name;
  }
  return null;
}

function runInstaller(parsed) {
  if (!fs.existsSync(installScript)) {
    console.error('[ERRO] Pacote incompleto: scripts/Install-Orchestrator.ps1 ausente.');
    process.exit(1);
  }

  if (!fs.existsSync(parsed.projectPath)) {
    console.error(`[ERRO] Projeto nao encontrado: ${parsed.projectPath}`);
    process.exit(2);
  }

  const shell = findPowerShell();
  if (!shell) {
    console.error('[ERRO] PowerShell nao encontrado.');
    process.exit(4);
  }

  const psArgs = [
    '-NoProfile',
    '-NonInteractive',
    '-ExecutionPolicy', 'Bypass',
    '-File', installScript,
    parsed.command,
    '-ProjectPath', parsed.projectPath,
    '-PackageRoot', packageRoot,
    '-NonInteractive',
    ...parsed.passthrough,
  ];

  console.log(`[orchestrator] pacote:  ${packageRoot}`);
  console.log(`[orchestrator] projeto: ${parsed.projectPath}`);
  console.log(`[orchestrator] comando: ${parsed.command}`);
  console.log(`[orchestrator] host:    ${os.platform()} / ${shell}`);

  const result = spawnSync(shell, psArgs, {
    stdio: 'inherit',
    windowsHide: true,
  });

  if (result.error) {
    console.error(`[ERRO] Falha ao iniciar PowerShell: ${result.error.message}`);
    process.exit(1);
  }

  process.exit(result.status === null ? 1 : result.status);
}

function main() {
  const parsed = parseArgs(process.argv.slice(2));
  if (parsed.help) {
    printHelp();
    process.exit(0);
  }

  if (parsed.command === 'version') return printVersion(parsed.versionJson);
  if (parsed.command === 'runtime') return require('./runtime-install').runRuntimeManagement(parsed.runtimeArgs);
  if (runtimeCommands.has(parsed.command)) return runRuntime(parsed);

  runInstaller(parsed);
}

main();

'use strict';

const { spawnSync } = require('node:child_process');
const { createHash, randomUUID, X509Certificate } = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: wait } = require('node:timers/promises');
const {
  runtimeName, runtimeSource, installedRuntimePath, locateRuntime, findRuntime, launch, fail,
} = require('./runtime');

const usage = 'orchestrator runtime install [--build | --from <arquivo>]';
const windows = process.platform === 'win32';
const stem = 'orchestrator-runtime-rs';
const suffix = windows ? '.exe' : '';

function expectedVersion() {
  const manifest = fs.readFileSync(path.join(runtimeSource, 'Cargo.toml'), 'utf8');
  const section = manifest.split(/^\s*\[package\]\s*$/m)[1]?.split(/^\s*\[/m)[0];
  const version = section?.match(/^\s*version\s*=\s*['"]([^'"]+)['"]/m)?.[1];
  if (!version) throw new Error('Versão ausente em runtime-rs/Cargo.toml.');
  return version;
}

function probeVersion(bin) {
  const result = spawnSync(bin, ['--version'], { encoding: 'utf8', timeout: 60000, windowsHide: true });
  const version = result.stdout?.trim().match(/(?:^|[ \t])v?(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]+)?)$/)?.[1];
  if (result.status !== 0 || !version) throw new Error('O binário Rust não respondeu com uma versão válida a --version.');
  return version;
}

async function renameWithRetry(from, to) {
  const deadline = Date.now() + 5000;
  for (;;) {
    try {
      await fs.promises.rename(from, to);
      return;
    } catch (error) {
      if (!['EPERM', 'EBUSY', 'EACCES'].includes(error.code) || Date.now() >= deadline) throw error;
      await wait(100);
    }
  }
}

async function replaceBinary(staged, destination, backup, { win = windows, rename = renameWithRetry } = {}) {
  let moved = false;
  if (win) {
    try {
      await rename(destination, backup);
      moved = true;
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
  }
  try {
    await rename(staged, destination);
  } catch (error) {
    if (moved) {
      try { await rename(backup, destination); }
      catch { throw new Error(`Falha ao instalar e restaurar o runtime. O binário anterior está em ${backup}.`); }
    }
    throw error;
  }
}

async function cleanTemporary(file) {
  try { await fs.promises.rm(file, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); }
  catch { console.error(`[AVISO] Não foi possível remover o temporário: ${file}`); }
}

async function installBinary(source, expected) {
  if (!fs.statSync(source).isFile()) throw new Error('A origem do runtime deve ser um arquivo comum.');
  const destination = installedRuntimePath();
  const dir = path.dirname(destination);
  fs.mkdirSync(dir, { recursive: true });
  const id = `${process.pid}-${randomUUID()}`;
  const staged = path.join(dir, `${stem}.new-${id}${suffix}`);
  const backup = path.join(dir, `${stem}.old-${id}${suffix}`);
  const oldNames = windows ? fs.readdirSync(dir).filter((name) => /^orchestrator-runtime-rs\.old-\d+-[0-9a-f-]{36}\.exe$/.test(name)) : [];
  try {
    fs.copyFileSync(source, staged, fs.constants.COPYFILE_EXCL);
    if (!windows) fs.chmodSync(staged, 0o755);
    const fd = fs.openSync(staged, 'r+');
    try { fs.fsyncSync(fd); } finally { fs.closeSync(fd); }
    const actual = probeVersion(staged);
    if (actual !== expected) throw new Error(`Versão incompatível: esperada ${expected}, encontrada ${actual}.`);
    await replaceBinary(staged, destination, backup);
    for (const name of oldNames) {
      try { fs.unlinkSync(path.join(dir, name)); } catch { /* Pode estar em uso. */ }
    }
  } finally {
    await cleanTemporary(staged);
  }
  console.log(`Runtime Rust ${expected} instalado em ${destination}.`);
  if (locateRuntime() !== destination) {
    console.error('[AVISO] ORCHESTRATOR_RUNTIME_BIN ou o build em runtime-rs/target/release tem precedência. Confira com orchestrator runtime status.');
  }
  console.log('Reinicie os clientes MCP abertos para usar o novo runtime.');
}

async function install(args) {
  const from = args.length === 2 && args[0] === '--from' && args[1] && !args[1].startsWith('--');
  if (args.length && !from && !(args.length === 1 && args[0] === '--build')) return fail(2, usage);
  if (!args.length) {
    const cargo = spawnSync('cargo', ['--version'], { stdio: 'ignore', timeout: 60000, windowsHide: true });
    if (cargo.status !== 0) return fail(4, 'Cargo não disponível. Use orchestrator runtime install --from <arquivo> ou configure o Cargo e use orchestrator runtime install --build.');
  }
  const expected = expectedVersion();
  if (from) return installBinary(path.resolve(args[1]), expected);
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'orchestrator-runtime-'));
  try {
    const result = await launch('cargo', ['build', '--release', '--locked', '--manifest-path', path.join(runtimeSource, 'Cargo.toml'), '--target-dir', temp], runtimeSource);
    if (result.code !== 0) return fail(result.code || 1, 'Falha ao compilar com Cargo. Confira a toolchain ou use orchestrator runtime install --from <arquivo>.');
    const bin = path.join(temp, 'release', runtimeName);
    if (!fs.existsSync(bin)) throw new Error('Cargo não produziu o binário esperado na pasta temporária.');
    await installBinary(bin, expected);
  } finally {
    await cleanTemporary(temp);
  }
}

// Espelha a leitura local em runtime-rs/src/ai_host.rs. Não sonda a rede nem imprime dados da configuração.
function aiHostStatus() {
  const prefix = 'ORCHESTRATOR_AI_HOST_';
  const names = ['URL', 'TOKEN', 'TOKEN_FILE', 'CA_FILE', 'TIMEOUT_SECS'];
  const chosen = process.env[`${prefix}CONFIG`];
  const file = chosen || path.join(os.homedir(), '.orchestrator-ia', 'ai-host.env');
  const saved = new Map();
  const readText = (name) => new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(fs.readFileSync(name));
  try {
    if (chosen || fs.statSync(file, { throwIfNoEntry: false })?.isFile()) {
      for (const raw of readText(file).replace(/^\uFEFF+/, '').split(/\r?\n/)) {
        const line = raw.trim();
        if (!line || line.startsWith('#')) continue;
        const eq = line.indexOf('=');
        const name = line.slice(0, eq).trim();
        if (eq < 0 || !names.some((key) => `${prefix}${key}` === name)) return 'configuração inválida';
        let value = line.slice(eq + 1).trim().replace(/^(["'])(.*)\1$/, '$2');
        if (value && name.endsWith('_FILE')) value = path.resolve(path.dirname(file), value);
        saved.set(name, value);
      }
    }
    const get = (key) => {
      const name = `${prefix}${key}`;
      const env = process.env[name];
      return env?.trim() ? env : saved.get(name) || undefined;
    };
    if (!chosen && !names.some(get)) return 'não configurado';
    const url = get('URL')?.trim().replace(/\/+$/, '');
    const tokenPath = get('TOKEN_FILE');
    const token = (tokenPath ? readText(tokenPath) : get('TOKEN'))?.trim();
    const authority = url?.startsWith('http://') ? url.slice(7).split('/')[0] : '';
    const host = authority.includes(':') ? authority.slice(0, authority.lastIndexOf(':')) : authority;
    const local = !authority.includes('@') && ['localhost', '127.0.0.1', '[::1]'].includes(host);
    if ((!url?.startsWith('https://') && !local) || url?.includes('de-exemplo') || !/^[!-~]+$/.test(token ?? '') || token.includes('DE-EXEMPLO')) return 'configuração inválida';
    const timeout = get('TIMEOUT_SECS')?.trim();
    if (timeout !== undefined && (!/^\+?\d+$/.test(timeout) || BigInt(timeout) === 0n || BigInt(timeout) > 18446744073709551615n)) return 'configuração inválida';
    const ca = get('CA_FILE');
    if (ca) new X509Certificate(fs.readFileSync(ca));
    return 'configurado';
  } catch { return 'configuração inválida'; }
}

async function status() {
  const bin = findRuntime();
  let error;
  if (bin) {
    console.log(`Caminho: ${bin}`);
    try {
      console.log(`Versão: ${probeVersion(bin)}`);
      const hash = createHash('sha256');
      for await (const block of fs.createReadStream(bin)) hash.update(block);
      console.log(`Impressão digital: ${hash.digest('hex').slice(0, 16)}`);
    } catch { error = 'Não foi possível consultar a versão ou a impressão digital do runtime.'; }
  }
  console.log(`ai-host: ${aiHostStatus()}`);
  if (error) fail(1, error);
}

async function runRuntimeManagement(args) {
  const [action, ...rest] = args;
  if (!action || (args.length === 1 && ['--help', '-h', 'help'].includes(action))) {
    console.log(`${usage}\norchestrator runtime status\n--build usa Cargo e pode baixar dependências da compilação; não baixa um binário pronto.`);
    return;
  }
  try {
    if (action === 'install') await install(rest);
    else if (action === 'status' && !rest.length) await status();
    else fail(2, 'Consulte orchestrator runtime --help.');
  } catch (error) { fail(1, error.message); }
}

module.exports = { runRuntimeManagement, replaceBinary };

'use strict';

const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const { once } = require('node:events');

const { removeWithRetry } = require('./runtime-helpers');

function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'orchestrator-cli-'));
  t.after(() => removeWithRetry(root, true));
  const home = path.join(root, 'home');
  const project = path.join(root, 'project');
  for (const dir of ['home', 'project', 'package']) fs.mkdirSync(path.join(root, dir));
  const pkg = path.join(root, 'package');
  fs.cpSync(path.join(__dirname, '../bin'), path.join(pkg, 'bin'), { recursive: true });
  fs.copyFileSync(path.join(__dirname, '../VERSION'), path.join(pkg, 'VERSION'));
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^ORCHESTRATOR_/i.test(key)));
  Object.assign(env, { HOME: home, USERPROFILE: home });
  const run = (...args) => {
    const result = spawnSync(process.execPath, [path.join(pkg, 'bin/orchestrator.js'), ...args], {
      cwd: project, env, encoding: 'utf8', timeout: 60000,
    });
    assert.ifError(result.error);
    return result;
  };
  return { env, project, home, pkg, cli: path.join(pkg, 'bin/orchestrator.js'), run };
}

test('invalid explicit runtime exits 4 without writing to stdout', (t) => {
  const { env, project, run } = fixture(t);
  env.ORCHESTRATOR_RUNTIME_BIN = path.join(project, 'missing-runtime');
  const result = run('task', 'list', '--json');
  assert.equal(result.status, 4, result.stderr);
  assert.equal(result.stdout, '');
  assert.ok(result.stderr.includes(env.ORCHESTRATOR_RUNTIME_BIN));
  assert.match(result.stderr, /cargo build --release/);
});

test('runtime gets literal prompt and diagnostics stay off stdout', (t) => {
  const { env, project, run } = fixture(t);
  env.ORCHESTRATOR_RUNTIME_BIN = process.execPath;
  fs.writeFileSync(path.join(project, 'run'), 'console.log(JSON.stringify(process.argv.slice(2))); process.exitCode = 130;');
  const prompt = 'a "quote" with spaces and a line break\n\u00e1\\';
  const result = run('run', '--prompt', prompt, '--profile=balanced', '--verbose');
  assert.equal(result.status, 130, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), ['--prompt', prompt]);
  assert.match(result.stderr, /\[orchestrator\] runtime:/);
});

function fake(project, command, source = 'console.log(JSON.stringify({ args: process.argv.slice(2), cwd: process.cwd() }));') {
  fs.writeFileSync(path.join(project, command), source);
}

function copyRuntime(dir) {
  fs.mkdirSync(dir, { recursive: true });
  const exe = path.join(dir, `orchestrator-runtime-rs${process.platform === 'win32' ? '.exe' : ''}`);
  fs.copyFileSync(process.execPath, exe);
  return exe;
}

test('runtime lookup respects override, release and home; ignores debug and PATH', async (t) => {
  const { env, project, pkg, home, run } = fixture(t);
  fake(project, 'health');
  const release = copyRuntime(path.join(pkg, 'runtime-rs/target/release'));
  const installed = copyRuntime(path.join(home, '.orchestrator-ia/bin'));
  const explicit = copyRuntime(path.join(project, 'explicit'));
  const check = (exe) => {
    const result = run('health');
    assert.equal(result.status, 0, result.stderr);
    assert.ok(result.stderr.includes(`[orchestrator] runtime: ${exe}`), result.stderr);
    assert.deepEqual(JSON.parse(result.stdout), { args: [], cwd: fs.realpathSync(project) });
  };
  env.ORCHESTRATOR_RUNTIME_BIN = path.relative(project, explicit);
  check(explicit);
  env.ORCHESTRATOR_RUNTIME_BIN = path.dirname(explicit);
  assert.equal(run('health').status, 4);
  delete env.ORCHESTRATOR_RUNTIME_BIN;
  check(release);
  await removeWithRetry(release);
  check(installed);
  await removeWithRetry(installed);
  copyRuntime(path.join(pkg, 'runtime-rs/target/debug'));
  const pathDir = path.join(project, 'on-path');
  const pathExe = copyRuntime(pathDir);
  fs.copyFileSync(pathExe, path.join(pathDir, `python${process.platform === 'win32' ? '.exe' : ''}`));
  for (const key of Object.keys(env)) if (key.toLowerCase() === 'path') delete env[key];
  env.PATH = pathDir;
  const missing = run('health');
  assert.equal(missing.status, 4);
  assert.equal(missing.stdout, '');
  assert.ok(missing.stderr.includes(release) && missing.stderr.includes(installed));
});

test('runtime commands are translated without altering option values', (t) => {
  const { env, project, run } = fixture(t);
  env.ORCHESTRATOR_RUNTIME_BIN = process.execPath;
  const sub = path.join(project, 'sub');
  fs.mkdirSync(sub);
  const cases = [
    [['cancel', 'id'], 'cancel', ['id']],
    [['resume', 'id', '--message', '--fake-agents'], 'resume', ['id', '--message', '--fake-agents']],
    [['task', 'cancel', 'id'], 'cancel', ['id']],
    [['task', 'resume', 'id', '--message', '--fake-agents'], 'resume', ['id', '--message', '--fake-agents']],
    [['task', 'watch', 'id', '--verbose'], 'task', ['watch', 'id', '--verbose']],
    [['mcp', 'serve'], 'mcp', []],
    [['mcp', 'serve', '--transport', 'stdio'], 'mcp', []],
    [['mcp', 'serve', '--transport=stdio', '--project=sub'], 'mcp', [`--project=${sub}`], sub],
    [['agents', 'list', '--json', '--project', 'sub'], 'agents', [], sub],
    [['agents', 'ls'], 'agents', []],
    [['agents'], 'agents', []],
    [['run', '--prompt', '--project', '--profile', 'balanced'], 'run', ['--prompt', '--project']],
    [['run', '--prompt=--dry-run'], 'run', ['--prompt=--dry-run']],
    [['run', '--prompt', '--dry-run'], 'run', ['--prompt', '--dry-run']],
    [['run', '--prompt', 'x', '--scope', 'src', '--scope=docs', '--background'], 'run', ['--prompt', 'x', '--scope', 'src', '--scope=docs', '--background']],
    [['server', '--workspace', 'a b', '--port', '0'], 'server', ['--workspace', 'a b', '--port', '0']],
  ];
  for (const [argv, command, args, cwd = project] of cases) {
    fake(cwd, command);
    const result = run(...argv);
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(JSON.parse(result.stdout), { args, cwd: fs.realpathSync(cwd) });
    assert.ok(result.stderr.includes('[orchestrator] projeto:'));
    assert.ok(result.stderr.includes('[orchestrator] comando:'));
  }
});

test('mcp serve uses the current directory for an explicitly empty project', (t) => {
  const { env, project, run } = fixture(t);
  env.ORCHESTRATOR_RUNTIME_BIN = process.execPath;
  fake(project, 'mcp');
  for (const [flags, args] of [
    [['--project', ''], ['--project', project]],
    [['--project='], [`--project=${project}`]],
  ]) {
    const result = run('mcp', 'serve', ...flags);
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(JSON.parse(result.stdout), { args, cwd: fs.realpathSync(project) });
    assert.match(result.stderr, /\[AVISO\].*--project/);
    const refused = run('health', ...flags);
    assert.equal(refused.status, 2, refused.stderr);
    assert.equal(refused.stdout, '');
  }
  const missing = run('mcp', 'serve', '--project');
  assert.equal(missing.status, 2, missing.stderr);
  assert.equal(missing.stdout, '');
});

test('unsupported options are named and refused before spawning', (t) => {
  const { project, env, run } = fixture(t);
  env.ORCHESTRATOR_RUNTIME_BIN = path.join(project, 'missing');
  for (const [prefix, option] of [
    ...['--dry-run', '--loop=bug', '--fake-agents', '--profile=other', '--quiet', '--manager-provider=x'].map((flag) => [['run', '--prompt', 'x'], flag]),
    [['task', 'resume', 'id'], '--fake-agents'],
    ...['--transport=other', '--host=x', '--port=1', '--fake-agents'].map((flag) => [['mcp', 'serve'], flag]),
    [['agents'], '--text'],
  ]) {
    const result = run(...prefix, option);
    assert.equal(result.status, 2, result.stderr);
    assert.ok(result.stderr.includes(option.split('=')[0]));
    assert.equal(result.stdout, '');
  }
});

test('plain version uses VERSION and JSON version delegates identity', (t) => {
  const { project, pkg, env, run } = fixture(t);
  const version = fs.readFileSync(path.join(pkg, 'VERSION'), 'utf8').trim();
  env.ORCHESTRATOR_RUNTIME_BIN = path.join(project, 'missing');
  assert.equal(run('version').stdout.trim(), version);
  assert.equal(run('version', '--json').status, 4);
  env.ORCHESTRATOR_RUNTIME_BIN = process.execPath;
  fake(project, 'identity', 'console.log(JSON.stringify({runtime_version:"runtime-test",code_fingerprint:"fingerprint-test"}));');
  const result = run('version', '--json');
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), { version, runtime_version: 'runtime-test', code_fingerprint: 'fingerprint-test' });
});

test('exit codes pass through and an invalid project is not a launch failure', (t) => {
  const { project, env, run } = fixture(t);
  env.ORCHESTRATOR_RUNTIME_BIN = process.execPath;
  for (const code of [0, 1, 3, 4, 130]) {
    fake(project, 'health', `process.exitCode = ${code};`);
    assert.equal(run('health').status, code);
  }
  const missing = run('health', '--project', 'missing');
  assert.equal(missing.status, 2);
  assert.match(missing.stderr, /Projeto/);
});

test('SIGINT reaches the child and the launcher waits for its cleanup', {
  skip: process.platform === 'win32' ? 'requires a POSIX process signal' : false,
  timeout: 60000,
}, async (t) => {
  const { project, env, cli } = fixture(t);
  env.ORCHESTRATOR_RUNTIME_BIN = process.execPath;
  fake(project, 'run', `
    process.on('SIGINT', () => console.log('interrupted'));
    process.stdin.once('data', () => { console.log('cleaned'); process.exit(130); });
    console.log('ready');
  `);
  const launcher = spawn(process.execPath, [cli, 'run', '--prompt', 'x'], { cwd: project, env, stdio: ['pipe', 'pipe', 'pipe'] });
  t.after(() => { launcher.stdin.destroy(); launcher.kill('SIGKILL'); });
  const closed = once(launcher, 'close');
  const lines = require('node:readline').createInterface({ input: launcher.stdout });
  const output = lines[Symbol.asyncIterator]();
  assert.equal((await output.next()).value, 'ready');
  launcher.kill('SIGINT');
  assert.equal((await output.next()).value, 'interrupted');
  assert.equal(launcher.exitCode, null);
  launcher.stdin.end('finish');
  assert.equal((await output.next()).value, 'cleaned');
  assert.deepEqual(await closed, [130, null]);
});

test('Windows console Ctrl+C reaches the child and the launcher waits for cleanup', {
  skip: process.platform !== 'win32' ? 'requires a Windows console' : false,
  timeout: 190000,
}, (t) => {
  const { project, env, cli } = fixture(t);
  env.ORCHESTRATOR_RUNTIME_BIN = process.execPath;
  fake(project, 'run', `
    const fs = require('node:fs');
    process.on('SIGINT', () => fs.writeFileSync('interrupted', ''));
    const deadline = Date.now() + 120000;
    setInterval(() => {
      if (fs.existsSync('finish')) {
        fs.writeFileSync('cleaned', '');
        process.exit(130);
      }
      if (Date.now() >= deadline) process.exit(1);
    }, 50);
    fs.writeFileSync('ready', '');
  `);
  const result = spawnSync('powershell.exe', [
    '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File',
    path.join(__dirname, 'Invoke-RuntimeConsoleTest.ps1'), process.execPath, cli, project,
  ], { cwd: project, env, encoding: 'utf8', timeout: 185000 });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  assert.ok(fs.existsSync(path.join(project, 'cleaned')));
  assert.equal(fs.readFileSync(path.join(project, 'launcher-exit'), 'utf8'), '130');
});

test('top-level help separates supported and unavailable commands', (t) => {
  const { run } = fixture(t);
  const result = run('--help');
  assert.equal(result.status, 0, result.stderr);
  const [available, unavailable] = result.stdout.split('Ainda n\u00e3o dispon\u00edvel no runtime em Rust:');
  assert.match(available, /orchestrator health/);
  assert.match(available, /orchestrator mcp serve \[--transport stdio\]/);
  assert.doesNotMatch(available, /cursor configure/);
  assert.match(unavailable, /cursor configure\|verify\|print-config/);
  assert.match(unavailable, /mcp serve --transport http/);
});

for (const args of [
  ['task', 'create'], ['task', 'run'], ['mcp', 'serve', '--transport', 'http'],
  ['mcp', 'status'], ['mcp', 'doctor'], ['cursor', 'configure'], ['cursor', 'verify'], ['cursor', 'print-config'],
]) {
  test(`${args.join(' ')} reports not_available without a binary`, (t) => {
    const { env, project, run } = fixture(t);
    env.ORCHESTRATOR_RUNTIME_BIN = path.join(project, 'missing-runtime');
    const command = args.join(' ');
    const result = run(...args, '--json');
    assert.equal(result.status, 5, result.stderr);
    assert.deepEqual(JSON.parse(result.stdout), { error: 'not_available', command });
    assert.ok(result.stderr.includes(command));
    const plain = run(...args);
    assert.equal(plain.status, 5, plain.stderr);
    assert.equal(plain.stdout, '');
    assert.ok(plain.stderr.includes(command));
  });
}

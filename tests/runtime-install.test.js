'use strict';

const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const { replaceBinary } = require('../bin/runtime-install');
const { removeWithRetry } = require('./runtime-helpers');

const win = process.platform === 'win32';
const suffix = win ? '.exe' : '';
const name = `orchestrator-runtime-rs${suffix}`;
const digest = (file) => createHash('sha256').update(fs.readFileSync(file)).digest('hex');

function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'orch-runtime-install-'));
  const home = path.join(root, 'home');
  const pkg = path.join(root, 'package');
  const source = path.join(pkg, 'runtime-rs');
  const manifest = path.join(source, 'Cargo.toml');
  const profile = path.join(home, '.orchestrator-ia');
  const dest = path.join(profile, 'bin', name);
  const candidate = path.join(root, `candidate${suffix}`);
  const tmp = path.join(root, 'tmp');
  const emptyPath = path.join(root, 'empty-path');
  t.after(() => removeWithRetry(root, true));
  for (const dir of [source, profile, tmp, emptyPath]) fs.mkdirSync(dir, { recursive: true });
  fs.cpSync(path.join(__dirname, '../bin'), path.join(pkg, 'bin'), { recursive: true });
  fs.copyFileSync(path.join(__dirname, '../package.json'), path.join(pkg, 'package.json'));
  fs.writeFileSync(path.join(pkg, 'runtime-binaries.json'), JSON.stringify({ version: process.versions.node, binaries: {} }));
  fs.copyFileSync(process.execPath, candidate);
  const setVersion = (version) => fs.writeFileSync(manifest, `[package]\nname = 'fixture'\nversion = "${version}"\n`);
  setVersion(process.versions.node);
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^(ORCHESTRATOR_.*|NODE_OPTIONS|PATH|TMP|TEMP|TMPDIR)$/i.test(key)));
  Object.assign(env, { HOME: home, USERPROFILE: home, TMP: tmp, TEMP: tmp, TMPDIR: tmp, PATH: emptyPath });
  const run = (...args) => {
    const result = spawnSync(process.execPath, [path.join(pkg, 'bin', 'orchestrator.js'), 'runtime', ...args], {
      cwd: root, env, encoding: 'utf8', timeout: 120000, windowsHide: true,
    });
    assert.ifError(result.error);
    return result;
  };
  const install = () => {
    const result = run('install', '--from', path.basename(candidate));
    assert.equal(result.status, 0, result.stderr);
    assert.equal(digest(dest), digest(candidate));
    assert.ok(fs.readdirSync(path.dirname(dest)).every((entry) => !entry.includes('.new-')));
  };
  return { root, pkg, profile, source, manifest, dest, candidate, tmp, env, run, install, setVersion };
}

test('missing --from source has a dedicated diagnostic', (t) => {
  const f = fixture(t);
  const result = f.run('install', '--from', 'missing-runtime');
  assert.equal(result.status, 1);
  assert.match(result.stderr, /Arquivo não encontrado:.*missing-runtime/);
  assert.doesNotMatch(result.stderr, /ENOENT/);
  assert.ok(!fs.existsSync(path.dirname(f.dest)));
});

test('installation cleans abandoned stages, but keeps live stages', { timeout: 360000 }, async (t) => {
  const f = fixture(t);
  const ended = spawn(process.execPath, ['-e', ''], { windowsHide: true });
  assert.deepEqual(await once(ended, 'close'), [0, null]);
  const dir = path.dirname(f.dest);
  fs.mkdirSync(dir);
  const stage = (pid) => path.join(dir, `orchestrator-runtime-rs.new-${pid}-12345678-abcd-4000-8000-123456789abc${suffix}`);
  for (const pid of [ended.pid, process.pid]) fs.writeFileSync(stage(pid), 'fixture');
  const result = f.run('install', '--from', f.candidate);
  assert.equal(result.status, 0, result.stderr);
  assert.ok(!fs.existsSync(stage(ended.pid)));
  assert.equal(fs.readFileSync(stage(process.pid), 'utf8'), 'fixture');
});

test('Windows removes the newly retired executable when it is not in use', { skip: !win, timeout: 360000 }, (t) => {
  const f = fixture(t);
  f.install();
  f.install();
  assert.deepEqual(fs.readdirSync(path.dirname(f.dest)), [name]);
});

test('install --from preserves profile files and refuses an incompatible or invalid replacement', { timeout: 360000 }, (t) => {
  const f = fixture(t);
  const config = path.join(f.profile, 'ai-host.env');
  const unrelated = path.join(f.profile, 'unrelated');
  fs.writeFileSync(config, '# untouched\n');
  fs.writeFileSync(unrelated, 'unchanged');
  f.install();
  const before = digest(f.dest);
  f.setVersion('0.0.0');
  const mismatch = f.run('install', '--from', f.candidate);
  assert.equal(mismatch.status, 1);
  assert.match(mismatch.stderr, /0\.0\.0/);
  const invalid = path.join(f.root, `invalid${suffix}`);
  fs.writeFileSync(invalid, 'not an executable');
  assert.equal(f.run('install', '--from', invalid).status, 1);
  assert.equal(digest(f.dest), before);
  assert.equal(fs.readFileSync(config, 'utf8'), '# untouched\n');
  assert.equal(fs.readFileSync(unrelated, 'utf8'), 'unchanged');
  assert.deepEqual(fs.readdirSync(path.dirname(f.dest)), [name]);
});

test('status reports the selected runtime and does not echo malformed config', { timeout: 360000 }, (t) => {
  const f = fixture(t);
  assert.equal(f.run('status').status, 4);
  f.install();
  const result = f.run('status');
  assert.equal(result.status, 0, result.stderr);
  assert.ok(result.stdout.includes(f.dest));
  assert.ok(result.stdout.includes(process.versions.node));
  assert.ok(result.stdout.includes(digest(f.dest).slice(0, 16)));
  assert.match(result.stdout, /ai-host: não configurado/);
  const marker = `unexpected-${process.pid}`;
  fs.writeFileSync(path.join(f.profile, 'ai-host.env'), `\uFEFF# comment\n${marker}\n`);
  const invalid = f.run('status');
  assert.equal(invalid.status, 0, invalid.stderr);
  assert.match(invalid.stdout, /ai-host: configuração inválida/);
  assert.ok(!(invalid.stdout + invalid.stderr).includes(marker));
  f.env.ORCHESTRATOR_RUNTIME_BIN = process.execPath;
  const selected = f.run('status');
  assert.equal(selected.status, 0, selected.stderr);
  assert.ok(selected.stdout.includes(process.execPath));
});

test('build requests a locked release in a disposable target; no option selects Cargo', { timeout: 360000 }, async (t) => {
  const f = fixture(t);
  const missing = f.run('install');
  assert.equal(missing.status, 4, missing.stderr);
  assert.match(missing.stderr, /--from/);
  assert.match(missing.stderr, /--build/);
  for (const args of [['--from'], ['--from', f.candidate, '--build'], ['--unknown']]) {
    assert.equal(f.run('install', ...args).status, 2);
  }
  f.env.CARGO_BUILD_TARGET = 'fixture-target';
  const cargoPath = path.join(f.env.PATH, `cargo${suffix}`);
  fs.copyFileSync(process.execPath, cargoPath);
  fs.writeFileSync(path.join(f.source, 'build'), `
    const assert = require('node:assert/strict');
    const fs = require('node:fs');
    const path = require('node:path');
    const args = process.argv.slice(2);
    assert.deepEqual(args.slice(0, -1), ['--release', '--locked', '--manifest-path', ${JSON.stringify(f.manifest)}, '--message-format=json-render-diagnostics', '--target-dir']);
    const target = args.at(-1);
    assert.equal(path.dirname(target), ${JSON.stringify(f.tmp)});
    const out = path.join(target, process.env.CARGO_BUILD_TARGET, 'release');
    fs.mkdirSync(out, { recursive: true });
    const executable = path.join(out, ${JSON.stringify(name)});
    fs.copyFileSync(${JSON.stringify(f.candidate)}, executable);
    console.error('cargo fixture progress');
    console.log('not JSON');
    console.log(JSON.stringify({ reason: 'compiler-artifact', target: { name: 'orchestrator-runtime-rs', kind: ['bin'] }, executable }));
  `);
  for (const args of [['--build'], []]) {
    const result = f.run('install', ...args);
    assert.equal(result.status, 0, `${result.stdout}\n${result.stderr}`);
    assert.match(result.stderr, /cargo fixture progress/);
    assert.equal(digest(f.dest), digest(f.candidate));
    assert.deepEqual(fs.readdirSync(f.tmp), []);
    assert.ok(!fs.existsSync(path.join(f.source, 'target')));
    await removeWithRetry(f.dest);
  }
});

test('failed Windows replacement restores the previous executable', async (t) => {
  const f = fixture(t);
  fs.mkdirSync(path.dirname(f.dest));
  fs.writeFileSync(f.dest, 'old');
  const staged = path.join(path.dirname(f.dest), 'staged');
  const backup = path.join(path.dirname(f.dest), 'backup');
  fs.writeFileSync(staged, 'new');
  await assert.rejects(replaceBinary(staged, f.dest, backup, {
    win: true,
    rename: (from, to) => from === staged ? Promise.reject(new Error('injected failure')) : fs.promises.rename(from, to),
  }), /injected failure/);
  assert.equal(fs.readFileSync(f.dest, 'utf8'), 'old');
  assert.ok(!fs.existsSync(backup));
});

test('Windows upgrades while the old executable remains running and later cleans it', { skip: !win, timeout: 480000 }, async (t) => {
  const f = fixture(t);
  f.install();
  const original = digest(f.dest);
  const child = spawn(f.dest, ['-e', 'process.stdin.resume(); console.log("ready");'], {
    stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true,
  });
  const closed = once(child, 'close');
  try {
    const [ready] = await once(child.stdout, 'data', { signal: AbortSignal.timeout(60000) });
    assert.match(String(ready), /ready/);
    fs.appendFileSync(f.candidate, 'replacement');
    f.install();
    const dir = path.dirname(f.dest);
    const backups = () => fs.readdirSync(dir).filter((entry) => entry.includes('.old-'));
    assert.equal(backups().length, 1);
    const runningBackup = backups()[0];
    assert.equal(digest(path.join(dir, runningBackup)), original);
    f.install();
    assert.ok(backups().includes(runningBackup));
    assert.equal(child.exitCode, null);
    child.stdin.end();
    assert.deepEqual(await closed, [0, null]);
    // First wait for the OS to release a separate copy using the shared retry
    // policy, then let the installer clean the retired executable itself.
    await removeWithRetry(f.candidate);
    fs.copyFileSync(process.execPath, f.candidate);
    f.install();
    assert.ok(!backups().includes(runningBackup));
  } finally {
    child.stdin.end();
    await closed;
  }
});

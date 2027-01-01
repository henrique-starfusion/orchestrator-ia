'use strict';

const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { createHash } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const { removeWithRetry } = require('./runtime-helpers');

const key = `${process.platform}-${process.arch}`;
const suffix = process.platform === 'win32' ? '.exe' : '';
const sha = (data) => createHash('sha256').update(data).digest('hex');

test('verified installation uses an injected transport without changing HTTPS requirements', { timeout: 360000 }, async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'orch-download-'));
  t.after(() => removeWithRetry(root, true));
  const home = path.join(root, 'home');
  const bin = path.join(home, '.orchestrator-ia', 'bin');
  const dest = path.join(bin, `orchestrator-runtime-rs${suffix}`);
  fs.mkdirSync(bin, { recursive: true });
  fs.mkdirSync(path.join(root, 'runtime-rs'));
  fs.cpSync(path.join(__dirname, '../bin'), path.join(root, 'bin'), { recursive: true });
  fs.copyFileSync(path.join(__dirname, '../package.json'), path.join(root, 'package.json'));
  const version = process.versions.node;
  fs.writeFileSync(path.join(root, 'runtime-rs', 'Cargo.toml'), `[package]\nversion = '${version}'\n`);
  const body = fs.readFileSync(process.execPath);
  const entry = { name: `fixture${suffix}`, size: body.length, sha256: sha(body) };
  const small = Buffer.from('not executable');
  const smallEntry = { ...entry, size: small.length, sha256: sha(small) };
  let scenario;
  let hits;
  const server = http.createServer((req, res) => {
    hits += 1;
    switch (scenario) {
      case 'good': return res.end(body);
      case 'https':
        if (hits === 1) { res.writeHead(302, { Location: '/next' }); return res.end(); }
        return res.end(body);
      case 'http': {
        res.writeHead(302, { Location: `http://localhost:${server.address().port}/next` });
        return res.end();
      }
      case '404': res.writeHead(404); return res.end();
      case 'silent': return;
      case 'cut':
        res.writeHead(200, { 'Content-Length': small.length });
        res.write(small.subarray(0, 2), () => res.destroy());
        return;
      case 'long': res.write(small); return res.end('extra');
      case 'short': res.write(small.subarray(0, 2)); return res.end();
      default: return res.end(small);
    }
  });
  server.listen(0, 'localhost');
  await once(server, 'listening');
  t.after(() => { server.closeAllConnections(); return new Promise((resolve) => server.close(resolve)); });
  const address = server.address();
  const runner = `
    const assert = require('node:assert/strict');
    const http = require('node:http');
    const { runRuntimeManagement } = require('./bin/runtime-install');
    const [, , port, mode, ...args] = process.argv;
    const request = (url, options, callback) => {
      assert.equal(url.protocol, 'https:');
      assert.equal(options.rejectUnauthorized, true);
      assert.deepEqual(Object.keys(options.headers).sort(), ['Accept-Encoding', 'User-Agent']);
      return http.request({ ...options, hostname: 'localhost', port, path: url.pathname }, callback);
    };
    runRuntimeManagement(['install', ...args], { request, idleMs: mode === 'silent' ? 2000 : 30000, totalMs: 120000 });
  `;
  fs.writeFileSync(path.join(root, 'runner.js'), runner);
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !/^(PATH|NODE_OPTIONS|ORCHESTRATOR_RUNTIME_BIN)$/i.test(name)));
  const tools = path.join(root, 'tools');
  fs.mkdirSync(tools);
  fs.copyFileSync(process.execPath, path.join(tools, `cargo${suffix}`));
  fs.writeFileSync(path.join(root, 'runtime-rs', 'build'), 'throw new Error("Cargo must not run");');
  Object.assign(env, { HOME: home, USERPROFILE: home, PATH: tools, NODE_TLS_REJECT_UNAUTHORIZED: '0' });
  async function run(mode, manifest, args = ['--download']) {
    scenario = mode;
    hits = 0;
    fs.writeFileSync(path.join(root, 'runtime-binaries.json'), JSON.stringify(manifest));
    const child = spawn(process.execPath, ['runner.js', String(address.port), mode, ...args], { cwd: root, env, windowsHide: true, timeout: 150000 });
    let stderr = '';
    child.stdout.resume();
    child.stderr.setEncoding('utf8').on('data', (text) => { stderr += text; });
    const [code] = await once(child, 'close');
    return { code, stderr };
  }
  const manifest = (item) => ({ version, binaries: { [key]: item } });
  for (const [mode, requests, args] of [['good', 1, []], ['https', 2, ['--download']]]) {
    const result = await run(mode, manifest(entry), args);
    assert.equal(result.code, 0, result.stderr);
    assert.equal(hits, requests);
    assert.equal(sha(fs.readFileSync(dest)), entry.sha256);
    assert.deepEqual(fs.readdirSync(bin), [path.basename(dest)]);
  }
  for (const [mode, item, message] of [
    ['hash', { ...smallEntry, sha256: '0'.repeat(64) }, /SHA-256/],
    ['header', { ...smallEntry, size: 1 }, /Tamanho/],
    ['long', smallEntry, /Tamanho/],
    ['short', smallEntry, /Tamanho/],
    ['cut', smallEntry, /interrompido/],
    ['http', smallEntry, /inseguro/],
    ['404', smallEntry, /HTTP 404/],
    ['silent', smallEntry, /Prazo excedido/],
  ]) {
    const result = await run(mode, manifest(item), mode === '404' ? [] : undefined);
    assert.equal(result.code, 1, result.stderr);
    assert.match(result.stderr, message);
    assert.doesNotMatch(result.stderr, /versão válida|Cargo must not run/);
    assert.equal(hits, 1);
    assert.equal(sha(fs.readFileSync(dest)), entry.sha256);
    assert.deepEqual(fs.readdirSync(bin), [path.basename(dest)]);
  }
  for (const missing of [{ version, binaries: {} }, { ...manifest(entry), version: '0.0.0' }]) {
    const result = await run('unused', missing);
    assert.equal(result.code, 4, result.stderr);
    assert.match(result.stderr, /Nenhum binário publicado/);
    assert.match(result.stderr, /--build/);
    assert.match(result.stderr, /--from/);
    assert.equal(hits, 0);
  }
});

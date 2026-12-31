'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');

function filesBelow(root, dir) {
  return fs.readdirSync(path.join(root, dir), { withFileTypes: true }).flatMap((entry) => {
    const name = `${dir}/${entry.name}`;
    return entry.isDirectory() ? filesBelow(root, name) : [name];
  });
}

test('npm pack includes exactly the Rust build inputs', { timeout: 180000 }, () => {
  const root = path.join(__dirname, '..');
  const windows = process.platform === 'win32';
  const result = spawnSync(windows ? 'npm.cmd' : 'npm', ['pack', '--dry-run', '--json', '--ignore-scripts'], {
    cwd: root, shell: windows, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024, timeout: 150000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  const packed = JSON.parse(result.stdout);
  const packageName = require('../package.json').name;
  const pack = Array.isArray(packed) ? packed.find(({ name }) => name === packageName) : packed[packageName];
  assert.ok(Array.isArray(pack?.files), `npm pack did not list files for ${packageName}`);
  // Conforme a versão, o npm inclui sozinho o README de cada pasta.
  const actual = pack.files.map(({ path: file }) => file)
    .filter((file) => file.startsWith('runtime-rs/') && file !== 'runtime-rs/README.md').sort();
  assert.deepEqual(actual, ['runtime-rs/Cargo.toml', 'runtime-rs/Cargo.lock', ...filesBelow(root, 'runtime-rs/src')].sort());
  assert.ok(pack.files.some(({ path: file }) => file === 'runtime-binaries.json'));
  const manifest = JSON.parse(fs.readFileSync(path.join(root, 'runtime-binaries.json'), 'utf8'));
  assert.match(manifest.version, /^\d+\.\d+\.\d+/);
  assert.ok(manifest.binaries && typeof manifest.binaries === 'object' && !Array.isArray(manifest.binaries));
});

test('CLI layers list both Node runtime management commands', () => {
  const doc = fs.readFileSync(path.join(__dirname, '../docs/cli-reference.md'), 'utf8');
  const table = doc.split('## Instalar e conferir')[0];
  for (const action of ['install', 'status']) {
    assert.ok(table.split(/\r?\n/).some((line) => line.startsWith('|') && line.includes(`\`runtime ${action}\``) && /\bNode\b/.test(line)), action);
  }
});

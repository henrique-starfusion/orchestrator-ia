'use strict';

const { createHash, randomUUID } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { setTimeout: wait } = require('node:timers/promises');
const { expectedVersion, probeVersion } = require('../bin/runtime-install');
const { manifestPath, maxSize, platformKey, readManifest } = require('../bin/runtime-download');

async function digest(file) {
  const hash = createHash('sha256');
  for await (const chunk of fs.createReadStream(file)) hash.update(chunk);
  return hash.digest('hex');
}

async function removeTemporary(file) {
  const deadline = Date.now() + 5000;
  for (;;) {
    try { await fs.promises.unlink(file); return; }
    catch (error) {
      if (error.code === 'ENOENT') return;
      if (!['EPERM', 'EBUSY', 'EACCES'].includes(error.code) || Date.now() >= deadline) {
        console.error('[AVISO] Não foi possível limpar um arquivo temporário.');
        return;
      }
      await wait(100);
    }
  }
}

async function prepare(args) {
  if (args.length !== 4 || args[0] !== '--binary' || args[2] !== '--out' || !args[1] || !args[3]) {
    throw new Error('Uso: node scripts/prepare-runtime-release.js --binary <arquivo> --out <pasta>');
  }
  const source = path.resolve(args[1]);
  const stat = fs.statSync(source, { throwIfNoEntry: false });
  if (!stat?.isFile() || stat.size < 1 || stat.size > maxSize) throw new Error('Binário ausente ou tamanho inválido.');
  const version = expectedVersion();
  const dir = path.resolve(args[3]);
  const name = `orchestrator-runtime-rs-${version}-${platformKey}${process.platform === 'win32' ? '.exe' : ''}`;
  const output = path.join(dir, name);
  const id = randomUUID();
  const staged = path.join(dir, `.prepare-${id}-${name}`);
  const stagedManifest = `${manifestPath}.${id}.tmp`;
  const prior = readManifest();
  fs.mkdirSync(dir, { recursive: true });
  try {
    fs.copyFileSync(source, staged, fs.constants.COPYFILE_EXCL);
    const { size } = fs.statSync(staged);
    if (size < 1 || size > maxSize) throw new Error('Tamanho inválido na cópia do binário.');
    if (process.platform !== 'win32') fs.chmodSync(staged, 0o755);
    const actual = probeVersion(staged);
    if (actual !== version) throw new Error(`Versão incompatível: esperada ${version}, encontrada ${actual}.`);
    const sha256 = await digest(staged);
    const binaries = prior.version === version ? { ...prior.binaries } : {};
    binaries[platformKey] = { name, size, sha256 };
    fs.writeFileSync(stagedManifest, `${JSON.stringify({ version, binaries }, null, 2)}\n`, { flag: 'wx' });
    try { fs.linkSync(staged, output); }
    catch (error) {
      if (error.code !== 'EEXIST') throw error;
      const existing = fs.lstatSync(output);
      if (!existing.isFile() || existing.size !== size || await digest(output) !== sha256) {
        throw new Error('O arquivo de saída já existe com conteúdo diferente.');
      }
    }
    fs.renameSync(stagedManifest, manifestPath);
    console.log(`Binário preparado para runtime-v${version}: ${name}. Nada foi publicado.`);
  } finally {
    await removeTemporary(staged);
    await removeTemporary(stagedManifest);
  }
}

prepare(process.argv.slice(2)).catch((error) => {
  console.error(`[ERRO] ${error.message}`);
  process.exitCode = 1;
});

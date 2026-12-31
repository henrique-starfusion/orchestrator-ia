'use strict';

const { createHash } = require('node:crypto');
const fs = require('node:fs');
const https = require('node:https');
const path = require('node:path');

const root = path.resolve(__dirname, '..');
const manifestPath = path.join(root, 'runtime-binaries.json');
const maxSize = 256 * 1024 * 1024;
const platformKey = `${process.platform}-${process.arch}`;
const versionPattern = /^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]+)?$/;

function readManifest() {
  try {
    const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
    if (typeof manifest.version !== 'string' || !versionPattern.test(manifest.version) ||
        !manifest.binaries || typeof manifest.binaries !== 'object' || Array.isArray(manifest.binaries)) {
      throw new Error();
    }
    for (const [key, entry] of Object.entries(manifest.binaries)) {
      if (!/^[a-z0-9]+-[a-z0-9]+$/.test(key) || !entry || typeof entry.name !== 'string' ||
          !/^[A-Za-z0-9_-][A-Za-z0-9._-]*$/.test(entry.name) || !Number.isSafeInteger(entry.size) ||
          entry.size < 1 || entry.size > maxSize || typeof entry.sha256 !== 'string' ||
          !/^[0-9a-f]{64}$/.test(entry.sha256)) throw new Error();
    }
    return manifest;
  } catch {
    throw new Error('Pacote incompleto: runtime-binaries.json ausente ou inválido.');
  }
}

function publishedBinary(expected) {
  const { version, binaries } = readManifest();
  if (version !== expected || !Object.hasOwn(binaries, platformKey)) return undefined;
  const entry = binaries[platformKey];
  const repo = new URL(require('../package.json').repository.url.replace(/^git\+/, ''));
  if (repo.protocol !== 'https:' || repo.username || repo.password || repo.search || repo.hash) {
    throw new Error('Endereço do repositório inválido no pacote.');
  }
  repo.pathname = `${repo.pathname.replace(/\.git$/, '').replace(/\/$/, '')}/releases/download/runtime-v${version}/${entry.name}`;
  return { ...entry, url: repo };
}

async function download(entry, staged, { request = https.request, idleMs = 30000, totalMs = 600000 } = {}) {
  const controller = new AbortController();
  const { signal } = controller;
  const total = setTimeout(() => controller.abort(), totalMs);
  let idle;
  let response;
  let file;
  const refreshIdle = () => {
    clearTimeout(idle);
    idle = setTimeout(() => controller.abort(), idleMs);
  };
  const networkError = () => new Error(signal.aborted
    ? 'Prazo excedido no download do runtime.' : 'Falha de rede no download do runtime.');
  const sizeError = () => new Error('Tamanho do runtime baixado não confere com o manifesto do pacote.');
  let url = entry.url;
  try {
    for (let redirects = 0; ; redirects += 1) {
      if (url.protocol !== 'https:' || url.username || url.password) {
        throw new Error('Endereço ou redirecionamento inseguro: o download exige HTTPS sem credenciais.');
      }
      refreshIdle();
      try {
        response = await new Promise((resolve, reject) => {
          const req = request(url, {
            signal, rejectUnauthorized: true, agent: false,
            headers: { 'User-Agent': 'orchestrator-runtime', 'Accept-Encoding': 'identity' },
          }, resolve);
          req.on('error', reject);
          req.end();
        });
      } catch { throw networkError(); }
      const status = response.statusCode;
      if ([301, 302, 303, 307, 308].includes(status)) {
        if (redirects >= 5 || !response.headers.location) throw new Error('Redirecionamento inválido ou em excesso no download do runtime.');
        try { url = new URL(response.headers.location, url); }
        catch { throw new Error('Redirecionamento inválido no download do runtime.'); }
        response.destroy();
        response = undefined;
        continue;
      }
      if (status === 404) throw new Error('HTTP 404: binário não encontrado na release do runtime.');
      if (status !== 200) throw new Error(`HTTP ${status} no download do runtime.`);
      break;
    }

    const declared = response.headers['content-length'];
    if (declared !== undefined && declared !== String(entry.size)) throw sizeError();
    const chunks = response[Symbol.asyncIterator]();
    file = await fs.promises.open(staged, 'wx', 0o600);
    const hash = createHash('sha256');
    let size = 0;
    for (;;) {
      let chunk;
      try { chunk = await chunks.next(); }
      catch {
        if (!signal.aborted && !response.complete) throw new Error('Download do runtime interrompido antes do fim da resposta.');
        throw networkError();
      }
      if (signal.aborted) throw networkError();
      if (chunk.done) break;
      refreshIdle();
      size += chunk.value.length;
      if (size > entry.size) throw sizeError();
      hash.update(chunk.value);
      for (let offset = 0; offset < chunk.value.length;) {
        const { bytesWritten } = await file.write(chunk.value, offset, chunk.value.length - offset);
        if (bytesWritten === 0) throw new Error('Não foi possível gravar o runtime temporário.');
        offset += bytesWritten;
      }
    }
    if (!response.complete) throw new Error('Download do runtime interrompido antes do fim da resposta.');
    if (size !== entry.size) throw sizeError();
    if (hash.digest('hex') !== entry.sha256) throw new Error('SHA-256 do runtime baixado não confere com o manifesto do pacote.');
  } finally {
    clearTimeout(total);
    clearTimeout(idle);
    response?.destroy();
    if (file) await file.close();
  }
}

module.exports = { download, publishedBinary, readManifest, manifestPath, maxSize, platformKey };

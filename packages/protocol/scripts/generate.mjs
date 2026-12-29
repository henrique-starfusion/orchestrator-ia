import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

import { compileFromFile } from 'json-schema-to-typescript';


const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const packageRoot = path.resolve(scriptDir, '..');
const repositoryRoot = path.resolve(packageRoot, '..', '..');
const schemaDir = path.join(packageRoot, 'schemas');
const sourceDir = path.join(packageRoot, 'src');
const checkOnly = process.argv.includes('--check');
const bannerComment = `/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */`;


function runPythonSchemaGenerator() {
  const candidates = process.platform === 'win32'
    ? [['python', []], ['py', ['-3']]]
    : [['python3', []], ['python', []]];
  const runtimeSrc = path.join(repositoryRoot, 'runtime', 'src');
  const env = {
    ...process.env,
    PYTHONPATH: runtimeSrc + (process.env.PYTHONPATH ? path.delimiter + process.env.PYTHONPATH : ''),
    PYTHONIOENCODING: 'utf-8',
    PYTHONUTF8: '1',
  };
  for (const [command, prefix] of candidates) {
    const args = [
      ...prefix,
      '-m',
      'orchestrator_runtime.protocol.generate',
      ...(checkOnly ? ['--check'] : []),
    ];
    const result = spawnSync(command, args, {
      cwd: repositoryRoot,
      encoding: 'utf8',
      env,
      windowsHide: true,
    });
    if (result.error?.code === 'ENOENT') {
      continue;
    }
    if (result.stdout) process.stdout.write(result.stdout);
    if (result.stderr) process.stderr.write(result.stderr);
    if (result.status !== 0) process.exit(result.status ?? 1);
    return;
  }
  throw new Error('Python 3.11+ not found for protocol schema generation');
}


function expectedIndex(entries) {
  const exports = entries.map(({ base, title }) => (
    `export type { ${title} } from './${base}';`
  ));
  return `${bannerComment}\n\n${exports.join('\n')}\n`;
}


function compareOrWrite(filePath, content, drift) {
  if (checkOnly) {
    const actual = fs.existsSync(filePath) ? fs.readFileSync(filePath, 'utf8') : null;
    // Git no Windows com core.autocrlf=true grava os arquivos em CRLF.
    if (actual?.replaceAll('\r\n', '\n') !== content) {
      drift.push(path.relative(packageRoot, filePath));
    }
    return;
  }
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  fs.writeFileSync(filePath, content, 'utf8');
}


async function main() {
  runPythonSchemaGenerator();
  const schemaFiles = fs.readdirSync(schemaDir)
    .filter((name) => name.endsWith('.json'))
    .sort();
  const entries = [];
  const drift = [];

  for (const schemaFile of schemaFiles) {
    const schemaPath = path.join(schemaDir, schemaFile);
    const schema = JSON.parse(fs.readFileSync(schemaPath, 'utf8'));
    const base = schemaFile.slice(0, -'.json'.length);
    const output = await compileFromFile(schemaPath, {
      bannerComment,
      style: {
        semi: true,
        singleQuote: true,
        tabWidth: 2,
      },
      unknownAny: false,
    });
    compareOrWrite(path.join(sourceDir, `${base}.ts`), output, drift);
    entries.push({ base, title: schema.title });
  }

  compareOrWrite(path.join(sourceDir, 'index.ts'), expectedIndex(entries), drift);
  const expectedTs = new Set([...entries.map(({ base }) => `${base}.ts`), 'index.ts']);
  if (fs.existsSync(sourceDir)) {
    for (const name of fs.readdirSync(sourceDir).filter((item) => item.endsWith('.ts'))) {
      if (!expectedTs.has(name)) {
        if (checkOnly) drift.push(path.join('src', name));
        else fs.unlinkSync(path.join(sourceDir, name));
      }
    }
  }

  if (drift.length) {
    console.error(`Generated TypeScript drift: ${[...new Set(drift)].sort().join(', ')}`);
    console.error('Run: npm --prefix packages/protocol run generate');
    process.exit(1);
  }
  console.log(`${checkOnly ? 'Checked' : 'Generated'} ${entries.length} TypeScript protocol types`);
}


await main();

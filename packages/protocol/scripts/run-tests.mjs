import { spawnSync } from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';


const packageRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const compiledTest = path.join(
  packageRoot,
  'node_modules',
  '.cache',
  'protocol-tests',
  'tests',
  'shared-fixtures.test.js',
);
const result = spawnSync(process.execPath, ['--test', compiledTest], {
  cwd: packageRoot,
  stdio: 'inherit',
  windowsHide: true,
});
process.exit(result.status ?? 1);

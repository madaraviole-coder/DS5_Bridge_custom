import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const project = fileURLToPath(new URL('../', import.meta.url));
const dist = path.join(project, 'dist');
const main = path.join(dist, 'main');
if (fs.existsSync(main)) {
  if (fs.realpathSync(main) !== path.join(fs.realpathSync(project), 'dist', 'main')) {
    throw new Error('The main build output resolves outside the companion project.');
  }
  fs.rmSync(main, { recursive: true, force: true });
}
const result = spawnSync(process.execPath, [
  path.join(project, 'node_modules/typescript/bin/tsc'),
  '-p', 'tsconfig.main.json'
], { cwd: project, stdio: 'inherit' });
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;

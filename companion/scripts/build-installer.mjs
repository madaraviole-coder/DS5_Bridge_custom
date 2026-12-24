import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const project = fileURLToPath(new URL('../', import.meta.url));
const buildRoot = path.resolve(project, '../build');
fs.mkdirSync(buildRoot, { recursive: true });
const stage = fs.mkdtempSync(path.join(buildRoot, 'companion-installer-app-'));

try {
  const metadata = JSON.parse(fs.readFileSync(path.join(project, 'package.json'), 'utf8'));
  delete metadata.build;
  delete metadata.devDependencies;
  delete metadata.scripts;
  fs.writeFileSync(path.join(stage, 'package.json'), JSON.stringify(metadata, null, 2));
  fs.cpSync(path.join(project, 'dist'), path.join(stage, 'dist'), { recursive: true });

  const lock = JSON.parse(fs.readFileSync(path.join(project, 'package-lock.json'), 'utf8'));
  for (const [name, dependency] of Object.entries(lock.packages)) {
    if (!name.startsWith('node_modules/') || dependency.dev) continue;
    const source = path.join(project, name);
    if (!fs.existsSync(source) && dependency.optional) continue;
    fs.cpSync(source, path.join(stage, name), { recursive: true, dereference: true });
  }

  const result = spawnSync(process.execPath, [
    path.join(project, 'node_modules/electron-builder/cli.js'),
    '--win', 'nsis', '--x64', `--config.directories.app=${stage}`,
    ...process.argv.slice(2)
  ], { cwd: project, stdio: 'inherit' });
  if (result.error) throw result.error;
  process.exitCode = result.status ?? 1;
} finally {
  if (path.dirname(fs.realpathSync(stage)) === fs.realpathSync(buildRoot)) {
    fs.rmSync(stage, { recursive: true, force: true });
  }
}

import fs from 'node:fs';
import path from 'node:path';
import { execSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { rcedit } from 'rcedit';

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const companionDir = path.resolve(scriptDir, '..');
const repoDir = path.resolve(companionDir, '..');
const electronDist = path.join(companionDir, 'node_modules', 'electron', 'dist');
const stamp = new Date().toISOString().replace(/[:.]/g, '-');
const outDir = path.join(companionDir, 'artifacts', `DS5 Bridge-win32-x64-${stamp}`);
const appDir = path.join(outDir, 'resources', 'app');
const assetDir = path.join('assets', 'controllers');
const appIcon = path.join(repoDir, assetDir, 'ds5-bridge_app-icon-tile.ico');
const bridgeDeviceExe = path.join(companionDir, 'native', 'bridge-device', 'target', 'x86_64-pc-windows-msvc', 'release', 'ds5-bridge-device.exe');
const bridgeCoreAddon = path.join(companionDir, 'native', 'bridge-core', 'target', 'x86_64-pc-windows-msvc', 'release', 'ds5-bridge-core.node');
const picoUniversalFlashNukeUf2 = path.join(companionDir, 'firmware', 'pico-universal-flash-nuke.uf2');
const picoUniversalFlashNukeSha256 = `${picoUniversalFlashNukeUf2}.sha256`;
const appPackage = JSON.parse(fs.readFileSync(path.join(companionDir, 'package.json'), 'utf8'));
const appAssets = [
  'ds5-bridge_app-icon-tile.ico',
  'ds5-bridge_app-icon-tile.png',
  'ds5-bridge_mark.ico',
  'ds5-bridge_mark.png'
];

function gitValue(args, fallback = 'unknown') {
  try {
    return execSync(`git ${args}`, {
      cwd: repoDir,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore']
    }).trim() || fallback;
  } catch {
    return fallback;
  }
}

function sourceNotice() {
  const commit = gitValue('rev-parse HEAD');
  const dirty = gitValue('status --porcelain', '') ? 'yes' : 'no';
  return [
    'DS5 Bridge source code:',
    'https://github.com/SundayMoments/DS5_Bridge',
    '',
    `This binary release corresponds to commit: ${commit}`,
    `Working tree dirty at build time: ${dirty}`,
    '',
    'License:',
    'GNU Affero General Public License v3.0 only',
    'See LICENSE and NOTICE.'
  ].join('\n') + '\n';
}

function copyRecursive(src, dest) {
  const stat = fs.statSync(src);
  if (stat.isDirectory()) {
    fs.mkdirSync(dest, { recursive: true });
    for (const entry of fs.readdirSync(src)) {
      copyRecursive(path.join(src, entry), path.join(dest, entry));
    }
    return;
  }
  fs.mkdirSync(path.dirname(dest), { recursive: true });
  fs.copyFileSync(src, dest);
}

if (!fs.existsSync(electronDist)) {
  throw new Error('Electron runtime is missing. Run npm install in companion/ first.');
}
if (!fs.existsSync(path.join(companionDir, 'dist'))) {
  throw new Error('Companion dist is missing. Run npm run build first.');
}
if (!fs.existsSync(bridgeDeviceExe)) {
  throw new Error('Bridge device helper is missing. Run npm run build:bridge-device first.');
}
if (!fs.existsSync(bridgeCoreAddon)) {
  throw new Error('Companion Rust core is missing. Run npm run build:bridge-core first.');
}
if (!fs.existsSync(picoUniversalFlashNukeUf2)) {
  throw new Error('Pico flash nuke UF2 is missing. Run npm run build:firmware-tools first.');
}
if (!fs.existsSync(picoUniversalFlashNukeSha256)) {
  throw new Error('Pico flash nuke SHA-256 manifest is missing. Run npm run build:firmware-tools first.');
}

copyRecursive(electronDist, outDir);
copyRecursive(path.join(repoDir, 'NOTICE'), path.join(outDir, 'NOTICE'));
copyRecursive(path.join(repoDir, 'lib', 'opus', 'COPYING'), path.join(outDir, 'OPUS-LICENSE.txt'));
fs.writeFileSync(path.join(outDir, 'SOURCE.txt'), sourceNotice(), 'utf8');

const electronExe = path.join(outDir, 'electron.exe');
const bridgeExe = path.join(outDir, 'DS5 Bridge.exe');
if (fs.existsSync(electronExe)) {
  fs.renameSync(electronExe, bridgeExe);
}
if (fs.existsSync(bridgeExe)) {
  await rcedit(bridgeExe, {
    icon: appIcon,
    'file-version': appPackage.version,
    'product-version': appPackage.version,
    'version-string': {
      FileDescription: 'DS5 Bridge Companion',
      InternalName: 'DS5 Bridge',
      OriginalFilename: 'DS5 Bridge.exe',
      ProductName: 'DS5 Bridge'
    }
  });
}

copyRecursive(path.join(companionDir, 'dist'), path.join(appDir, 'dist'));
copyRecursive(path.join(companionDir, 'package.json'), path.join(appDir, 'package.json'));
for (const asset of appAssets) {
  copyRecursive(path.join(repoDir, assetDir, asset), path.join(appDir, assetDir, asset));
}
copyRecursive(bridgeDeviceExe, path.join(outDir, 'resources', 'native', 'bridge-device', 'ds5-bridge-device.exe'));
copyRecursive(bridgeCoreAddon, path.join(outDir, 'resources', 'native', 'bridge-core', 'ds5-bridge-core.node'));
const speakerTestFile = 'test-speaker-tone-silence-tail.mp3';
copyRecursive(
  path.join(companionDir, 'src', 'renderer', 'assets', speakerTestFile),
  path.join(outDir, 'resources', 'native', 'bridge-device', speakerTestFile)
);
copyRecursive(picoUniversalFlashNukeUf2, path.join(outDir, 'resources', 'firmware', 'pico-universal-flash-nuke.uf2'));
copyRecursive(picoUniversalFlashNukeSha256, path.join(outDir, 'resources', 'firmware', 'pico-universal-flash-nuke.uf2.sha256'));
console.log(`Packaged companion at ${outDir}`);

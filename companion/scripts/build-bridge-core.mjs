import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, readFileSync } from 'node:fs';
import path from 'node:path';

const target = 'x86_64-pc-windows-msvc';
const crate = path.join('native', 'bridge-core');
const result = spawnSync('cargo', ['build', '--locked', '--release', '--target', target,
  '--manifest-path', path.join(crate, 'Cargo.toml')], { stdio: 'inherit' });
if (result.error) throw result.error;
if (result.status !== 0) process.exit(result.status ?? 1);
const output = path.join(crate, 'target', target, 'release');
const library = path.join(output, 'ds5_bridge_core.dll');
const addon = path.join(output, 'ds5-bridge-core.node');
if (!existsSync(addon) || !readFileSync(library).equals(readFileSync(addon))) {
  copyFileSync(library, addon);
}

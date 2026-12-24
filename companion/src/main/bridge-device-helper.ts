import { existsSync } from 'node:fs';
import path from 'node:path';

const helperName = 'ds5-bridge-device.exe';
const packagedPath = path.join('native', 'bridge-device', helperName);
const developmentPath = path.join(
  'native', 'bridge-device', 'target', 'x86_64-pc-windows-msvc', 'release', helperName
);

export function resolveBridgeDeviceHelperPath(): string {
  const packaged = process.resourcesPath && path.join(process.resourcesPath, packagedPath);
  if (packaged && existsSync(packaged)) return packaged;

  const development = (process as NodeJS.Process & { defaultApp?: boolean }).defaultApp
    || process.env.NODE_ENV === 'development'
    || process.env.VITEST === 'true';
  if (development) {
    for (const root of [path.resolve(__dirname, '..', '..', '..'), process.cwd()]) {
      const candidate = path.join(root, developmentPath);
      if (existsSync(candidate)) return candidate;
    }
  }
  throw new Error('Bridge device helper is missing. Run npm run build:bridge-device from companion/.');
}

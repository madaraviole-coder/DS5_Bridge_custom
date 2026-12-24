import type { PicoFirmwareActionResult } from '../shared/types';
import { requestBridgeHost } from './bridge-host-request';
import { PICO_UNIVERSAL_FLASH_NUKE_SHA256 } from './pico-universal-flash-nuke-hash';

export const PICO_UNIVERSAL_FLASH_NUKE_FILE = 'pico-universal-flash-nuke.uf2';
export const PICO_UNIVERSAL_FLASH_NUKE_SHA256_FILE = `${PICO_UNIVERSAL_FLASH_NUKE_FILE}.sha256`;

export interface PicoBootloaderDrive {
  root: string;
  info: string;
}

export interface PicoFirmwareUpdateOptions {
  enterBootloader: () => Promise<void>;
  driveRoots?: string[];
  nukeUf2Path?: string;
  nukeUf2Sha256Path?: string;
}

export function findPicoBootloaderDrive(driveRoots?: string[]): Promise<PicoBootloaderDrive | null> {
  return requestBridgeHost({ operation: 'firmware', action: 'find', driveRoots });
}

export function waitForPicoBootloaderDrive(
  driveRoots?: string[],
  timeoutMs?: number
): Promise<PicoBootloaderDrive | null> {
  return requestBridgeHost({
    operation: 'firmware',
    action: 'wait',
    driveRoots,
    timeoutMs: timeoutMs === undefined ? undefined : Math.max(0, Math.trunc(timeoutMs))
  });
}

export function mountPicoBootloaderDrive(
  options: PicoFirmwareUpdateOptions
): Promise<PicoFirmwareActionResult> {
  return requestBridgeHost({
    operation: 'firmware', action: 'mount', driveRoots: options.driveRoots
  }, options.enterBootloader);
}

export function flashPicoFirmwareUf2(
  sourcePath: string,
  options: PicoFirmwareUpdateOptions
): Promise<PicoFirmwareActionResult> {
  return requestBridgeHost({
    operation: 'firmware', action: 'flash', sourcePath, driveRoots: options.driveRoots
  }, options.enterBootloader);
}

export function nukePicoFlash(options: PicoFirmwareUpdateOptions): Promise<PicoFirmwareActionResult> {
  return requestBridgeHost({
    operation: 'firmware',
    action: 'nuke',
    driveRoots: options.driveRoots,
    sourcePath: options.nukeUf2Path,
    sha256Path: options.nukeUf2Sha256Path,
    embeddedHash: PICO_UNIVERSAL_FLASH_NUKE_SHA256
  }, options.enterBootloader);
}

import { readFileSync } from 'node:fs';
import { describe, expect, it, vi } from 'vitest';
import { companionIpcChannels, dispatchCompanionIpc } from './bridge-core';

const preloadSource = readFileSync(new URL('../preload.ts', import.meta.url), 'utf8');
const mainSource = readFileSync(new URL('./main.ts', import.meta.url), 'utf8');
const bridgeServiceSource = readFileSync(new URL('./bridge-service.ts', import.meta.url), 'utf8');
const bootloaderCoordinatorSource = readFileSync(
  new URL('./pico-bootloader-authorization-coordinator.ts', import.meta.url),
  'utf8'
);
const packageSource = readFileSync(new URL('../../package.json', import.meta.url), 'utf8');
const packageWinSource = readFileSync(new URL('../../scripts/package-win.mjs', import.meta.url), 'utf8');

function matches(source: string, pattern: RegExp): string[] {
  return [...source.matchAll(pattern)].map((match) => match[1] ?? '');
}

function uniqueSorted(values: string[]): string[] {
  return [...new Set(values)].sort();
}

function duplicateValues(values: string[]): string[] {
  const seen = new Set<string>();
  const duplicates = new Set<string>();
  for (const value of values) {
    if (seen.has(value)) {
      duplicates.add(value);
    }
    seen.add(value);
  }
  return [...duplicates].sort();
}

describe('IPC contract', () => {
  it('keeps every preload invoke channel backed by exactly one main handler', () => {
    const preloadChannels = matches(preloadSource, /ipcRenderer\.invoke\('([^']+)'/g);
    const mainChannels = companionIpcChannels();
    expect(mainSource).toContain('for (const channel of companionIpcChannels())');
    expect(mainSource).toContain('ipcMain.handle(channel,');

    expect(duplicateValues(preloadChannels)).toEqual([]);
    expect(duplicateValues(mainChannels)).toEqual([]);
    expect(uniqueSorted(preloadChannels)).toEqual(uniqueSorted(mainChannels));
  });

  it('dispatches the original typed arguments and enforces the native channel allowlist', async () => {
    const profile = { name: 'Test', executableName: 'sample.exe' };
    const saveGameProfile = vi.fn(async (input) => input);
    const getVersion = vi.fn(() => '2.1.0');
    const service = { saveGameProfile };
    const host = { 'app:getVersion': getVersion };
    await expect(dispatchCompanionIpc('bridge:saveGameProfile', service, host, [profile, 'extra'])).resolves.toBe(profile);
    expect(saveGameProfile).toHaveBeenCalledWith(profile);
    expect(dispatchCompanionIpc('app:getVersion', service, host, [])).toBe('2.1.0');
    expect(() => dispatchCompanionIpc('bridge:unknown', service, host, [])).toThrow('Unknown companion IPC channel');
  });

  it('returns unsubscribe functions for renderer event subscriptions', () => {
    expect(preloadSource).toContain("ipcRenderer.on('window:maximizedChanged', listener)");
    expect(preloadSource).toContain("ipcRenderer.removeListener('window:maximizedChanged', listener)");
    expect(preloadSource).toContain("ipcRenderer.on('bridge:snapshot', listener)");
    expect(preloadSource).toContain("ipcRenderer.removeListener('bridge:snapshot', listener)");
    expect(mainSource).toContain("sendToMainWindow('bridge:snapshot', snapshot)");
    expect(mainSource).toContain("mainWindow.webContents.send('window:maximizedChanged', mainWindow.isMaximized())");
  });

  it('allowlists every external link shown by the companion', () => {
    expect(mainSource).toContain('/^https:\\/\\/ko-fi\\.com\\/sundaymoments\\/?$/i.test(url)');
    expect(mainSource).toContain('/^https:\\/\\/ko-fi\\.com\\/s\\/d1f0a3b26f\\/?$/i.test(url)');
    expect(mainSource).toContain('/^https:\\/\\/github\\.com\\/SundayMoments\\/?$/i.test(url)');
    expect(mainSource).toContain('/^https:\\/\\/discord\\.gg\\/By5jhh73wr\\/?$/i.test(url)');
  });

  it('maps chord keyboard shortcuts to Windows virtual-key codes', () => {
    const keyCodeStart = bridgeServiceSource.indexOf('const VIRTUAL_KEY_CODES');
    expect(keyCodeStart).toBeGreaterThanOrEqual(0);
    const keyCodeEnd = bridgeServiceSource.indexOf('const MEDIA_ACTION_KEY_CODES', keyCodeStart);
    expect(keyCodeEnd).toBeGreaterThan(keyCodeStart);
    const keyCodeSource = bridgeServiceSource.slice(keyCodeStart, keyCodeEnd);

    expect(keyCodeSource).toContain('PRINTSCREEN: 0x2c');
    expect(keyCodeSource).toContain('PRTSC: 0x2c');
    expect(keyCodeSource).toContain('PRTSCN: 0x2c');
    expect(keyCodeSource).toContain('VIRTUAL_KEY_CODES[`NUMPAD${index}`] = 0x60 + index');
    expect(bridgeServiceSource).toContain('function normalizeVirtualKeyName');
  });

  it('exposes Pico firmware mount, flash, and nuke actions', () => {
    expect(preloadSource).toContain("ipcRenderer.invoke('bridge:mountPicoBootloader')");
    expect(preloadSource).toContain("ipcRenderer.invoke('bridge:flashPicoFirmware')");
    expect(preloadSource).toContain("ipcRenderer.invoke('bridge:nukePicoFlash')");
    expect(companionIpcChannels()).toContain('bridge:mountPicoBootloader');
    expect(companionIpcChannels()).toContain('bridge:flashPicoFirmware');
    expect(companionIpcChannels()).toContain('bridge:nukePicoFlash');
    expect(mainSource).toContain('function picoFirmwareErrorMessage(error: unknown): string');
    expect(mainSource).toContain('function runPicoFirmwareIpcAction(');
    expect(mainSource).toContain("return 'No companion bridge is connected. Connect the companion bridge, then try again.';");
    expect(bridgeServiceSource).toContain('async mountPicoBootloader(): Promise<void>');
    expect(bridgeServiceSource).toContain('new PicoBootloaderAuthorizationCoordinator(');
    expect(bootloaderCoordinatorSource).toContain('COMMAND_ID.ENTER_BOOTLOADER');
    expect(preloadSource).toContain("ipcRenderer.invoke('bridge:cancelBootloaderConfirmation')");
    expect(companionIpcChannels()).toContain('bridge:cancelBootloaderConfirmation');
    expect(mainSource).toContain("new BootloaderAuthorizationStore(app.getPath('userData'), safeStorage)");
  });

  it('exposes Wake-on-LAN through result-wrapped channels', () => {
    for (const channel of [
      'getWakeOnLan', 'getWakeOnLanTargets', 'getWakeOnLanReadiness', 'configureWakeOnLan',
      'setWakeOnLanEnabled', 'forgetWakeOnLan', 'cancelWakeOnLan'
    ]) {
      expect(preloadSource).toContain(`ipcRenderer.invoke('bridge:${channel}'`);
      expect(companionIpcChannels()).toContain(`bridge:${channel}`);
      expect(mainSource).toMatch(new RegExp(`"bridge:${channel}": [^\n]*wakeOnLanResult`));
    }
    // The sandboxed preload may only require electron.
    expect(preloadSource).not.toMatch(/^import (?!type)[^;]*from '\.\/shared/m);
  });

  it('exposes controller scan and pairing deletion actions', () => {
    expect(preloadSource).toContain("ipcRenderer.invoke('bridge:requestControllerScan')");
    expect(preloadSource).toContain("ipcRenderer.invoke('bridge:forgetControllerPairings')");
    expect(preloadSource).toContain(
      "ipcRenderer.invoke('bridge:forgetControllerPairing', bluetoothAddress)"
    );
    expect(companionIpcChannels()).toContain('bridge:requestControllerScan');
    expect(companionIpcChannels()).toContain('bridge:forgetControllerPairings');
    expect(companionIpcChannels()).toContain('bridge:forgetControllerPairing');
    expect(bridgeServiceSource).toContain('async requestControllerScan(): Promise<BridgeSnapshot>');
    expect(bridgeServiceSource).toContain('async forgetControllerPairings(): Promise<BridgeSnapshot>');
    expect(bridgeServiceSource).toContain(
      'async forgetControllerPairing(bluetoothAddress: string): Promise<BridgeSnapshot>'
    );
  });

  it('shows connected controller battery status in the tray tooltip', () => {
    expect(mainSource).toContain('function trayTooltipForSnapshot(snapshot: BridgeSnapshot): string');
    expect(mainSource).toContain('if (!snapshot.status?.controllerConnected)');
    expect(mainSource).toContain('return APP_NAME;');
    expect(mainSource).toContain("`${name} \\u2014 ${batteryPercent}%`");
    expect(mainSource).toContain("`${name} \\u2014 ${batteryPercent}% (charging)`");
    expect(mainSource).toContain(
      "`${name} \\u2014 ${batteryPercent}% (connected to power)`"
    );
    expect(mainSource).toContain('updateTrayPresentation(bridgeService.getSnapshot())');
    expect(mainSource).toContain("bridgeService.on('snapshot', (snapshot) => {");
    expect(mainSource).toContain('updateTrayPresentation(snapshot);');
  });

  it('loads the high-resolution tray mark icon without forcing a 16px resize', () => {
    expect(mainSource).toContain("const APP_TRAY_ICON_ICO = path.join('assets', 'controllers', 'ds5-bridge_mark.ico');");
    expect(mainSource).toContain("const APP_TRAY_ICON_PNG = path.join('assets', 'controllers', 'ds5-bridge_mark.png');");
    expect(mainSource).toContain('const icon = createImageAsset(APP_TRAY_ICON_ICO);');
    expect(mainSource).toContain('const pngIcon = createImageAsset(APP_TRAY_ICON_PNG);');
    expect(mainSource).not.toContain('return icon.resize({ width: 16');
    expect(packageSource).toContain('"ds5-bridge_mark.ico"');
    expect(packageWinSource).toContain("'ds5-bridge_mark.ico'");
  });

  it('exposes the battery percentage tray icon preference', () => {
    expect(preloadSource).toContain("ipcRenderer.invoke('bridge:setShowBatteryPercentTrayIcon', value)");
    expect(companionIpcChannels()).toContain('bridge:setShowBatteryPercentTrayIcon');
    expect(bridgeServiceSource).toContain('setShowBatteryPercentTrayIcon(enabled: boolean): BridgeSnapshot');
    expect(mainSource).toContain('function batteryTrayIcon(');
    expect(mainSource).toContain('snapshot.settings.showBatteryPercentTrayIcon');
    expect(mainSource).toContain("const powered = powerState !== 'battery';");
    expect(mainSource).toContain('createTrayBatteryIconBuffer(clampedPercent, powered)');
    expect(mainSource).toContain("if (rawPowerState === 0x01) return 'charging';");
    expect(mainSource).toContain("if (rawPowerState === 0x02) return 'external-power';");
  });

  it('exposes the wake-on-connect preference', () => {
    expect(preloadSource).toContain("ipcRenderer.invoke('bridge:setWakeOnConnectEnabled', value)");
    expect(companionIpcChannels()).toContain('bridge:setWakeOnConnectEnabled');
    expect(bridgeServiceSource).toContain('setWakeOnConnectEnabled(enabled: boolean): Promise<BridgeSnapshot>');
  });
});

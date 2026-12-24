import { existsSync } from 'node:fs';
import path from 'node:path';
import type { CompanionSettings, WindowsDeviceCleanupResult } from '../shared/types';
import type { WakeOnLanConfigurationInput } from '../shared/wake-on-lan-types';

interface RustCore {
  repairWindowsDevices(connected: boolean, resources: string | undefined, appRoot: string, stamp: string): Promise<string>;
  invoke(operation: string, request: string): string;
  ModsListener: new (port: number, allowMcp: boolean, host: (operation: string) => string) => RustModsListener;
  openWinUsb(executable: string, args: string[], retryMs: number, delayMs: number): Promise<RustWinUsb>;
  ipcChannels(): string[];
  dispatchIpc(channel: string, service: object, host: object, args: unknown[]): unknown;
  requestBridgeHost(executable: string, payload: string, confirm?: () => Promise<string>): Promise<string>;
  writeSettingsBackup(path: string, exportedAt: string, settings: string): Promise<void>;
  readSettingsBackup(path: string): Promise<string>;
  startBridgeHelper(executable: string, args: string[], env: Record<string, string> | undefined, pipes: boolean[]): Promise<RustHelperProcess>;
  runBridgeHelper(executable: string, args: string[], timeoutMs: number, maxBuffer: number): Promise<RustHelperOutput>;
  beginBridgeQuery(executable: string, args: string[], timeoutMs: number, maxBuffer: number): Promise<RustHelperQuery>;
  enterBridgeBootloader(host: WorkflowCallback): Promise<void>;
  bridgeBootloaderPayload(secret: Buffer, board: Buffer, nonce: Buffer, keyId: Buffer, challengeId: number, commandId: number): Buffer;
  WakeConfiguration: new () => RustWakeConfiguration;
  BridgePolling: new () => RustBridgePolling;
}

interface RustBridgePolling {
  start(callback: WorkflowCallback): void;
  stop(): void;
  setControllerConnected(connected?: boolean): void;
  shortcutsAllowed(): boolean;
  pauseUntil(untilMs: number): void;
  scheduleRediscovery(): void;
  clearRediscovery(): void;
  pollOnce(callback: WorkflowCallback, context: string): Promise<void>;
  resetSession(disconnected: boolean): void;
  sessionKey(): string | null | undefined;
  reapplyActive(): boolean;
  beginReapply(nowMs: number): string;
  finishReapply(generation: number, success: boolean, nowMs: number): boolean;
  beginSpeakerPreload(): number | null | undefined;
  speakerPreloaded(generation: number): void;
  appliedSessionKey(): string | null | undefined;
  nextCommandSequence(): number;
  enqueueEffect(name: 'command' | 'shortcut', callback: WorkflowCallback): Promise<void>;
  runBridgePlan(callback: WorkflowCallback, request: string): Promise<void>;
  readBridgeStatus(callback: WorkflowCallback): Promise<void>;
  renewPreview(nowMs: number): void;
  releasePreview(): void;
  previewActive(nowMs: number): boolean;
  expirePreview(nowMs: number): boolean;
  shortcutReadDue(nowMs: number): boolean;
  shortcutReadCompleted(failureAt?: number): void;
}

export function createBridgePolling(): RustBridgePolling {
  loadedCore ??= loadCore();
  return new loadedCore.BridgePolling();
}

export async function repairWindowsDevices(
  connected: boolean, resources: string | undefined, appRoot: string
): Promise<WindowsDeviceCleanupResult> {
  loadedCore ??= loadCore();
  return JSON.parse(await loadedCore.repairWindowsDevices(
    connected, resources, appRoot, new Date().toISOString()
  )) as WindowsDeviceCleanupResult;
}

export interface RustWakeConfiguration {
  configure(host: WorkflowCallback, transaction: number, input: WakeOnLanConfigurationInput, countries: readonly string[]): Promise<string>;
  mutate(host: WorkflowCallback, enabled?: boolean): Promise<string>;
  cancel(host: WorkflowCallback): Promise<void>;
  status(): string;
  stop(): void;
}

export function createWakeConfiguration(): RustWakeConfiguration {
  loadedCore ??= loadCore();
  return new loadedCore.WakeConfiguration();
}

export type WorkflowCallback = (request: string) => Promise<string>;

export function workflowCallback(
  operation: (name: string, payload: unknown) => unknown,
  safeError: (error: unknown) => boolean
): WorkflowCallback {
  return async (request) => {
    try {
      const { operation: name, input } = JSON.parse(request);
      return JSON.stringify({ ok: true, value: (await operation(name, input)) ?? null });
    } catch (error) {
      const safe = safeError(error);
      return JSON.stringify({
        ok: false,
        safe,
        ...(safe ? { message: error instanceof Error ? error.message : String(error) } : {})
      });
    }
  };
}

export function enterBridgeBootloader(callback: WorkflowCallback): Promise<void> {
  loadedCore ??= loadCore();
  return loadedCore.enterBridgeBootloader(callback);
}

export function bridgeBootloaderPayload(
  secret: Buffer, board: Buffer, nonce: Buffer, keyId: Buffer, challengeId: number, commandId: number
): Buffer {
  loadedCore ??= loadCore();
  return loadedCore.bridgeBootloaderPayload(secret, board, nonce, keyId, challengeId, commandId);
}

export interface RustHelperQuery {
  cancel(): void;
  result(): Promise<RustHelperOutput>;
}

export interface RustHelperOutput {
  stdout: string;
  stderr: string;
  code?: number;
  error?: string;
  notFound: boolean;
}

export interface RustHelperProcess {
  write(bytes: Buffer): Promise<void>;
  end(): Promise<void>;
  kill(signal: string): boolean;
  nextEvent(): Promise<{
    kind: string;
    bytes?: Buffer;
    code?: number;
    signal?: NodeJS.Signals;
    error?: string;
  } | null>;
}

export interface RustWinUsb {
  readonly path: string;
  request(payload: string): Promise<string>;
  nextEvent(): Promise<string | null>;
  close(): void;
}

export interface RustModsListener {
  readonly port: number;
  allowMcp(allow: boolean): void;
  close(): Promise<void>;
}

let loadedCore: RustCore | undefined;

export function invokeBridgeCore<T>(operation: string, input: object): T {
  loadedCore ??= loadCore();
  return JSON.parse(loadedCore.invoke(operation, JSON.stringify(input))) as T;
}

export function openWinUsbHelper(executable: string, args: string[], retryMs = 0, delayMs = 50): Promise<RustWinUsb> {
  loadedCore ??= loadCore();
  return loadedCore.openWinUsb(executable, args, retryMs, delayMs);
}

export function companionIpcChannels(): string[] {
  loadedCore ??= loadCore();
  return loadedCore.ipcChannels();
}

export function dispatchCompanionIpc(channel: string, service: object, host: object, args: unknown[]): unknown {
  loadedCore ??= loadCore();
  return loadedCore.dispatchIpc(channel, service, host, args);
}

export async function runBridgeHost<T>(executable: string, request: object, enterBootloader?: () => Promise<void>): Promise<T> {
  loadedCore ??= loadCore();
  const confirm = enterBootloader && (async () => {
    await enterBootloader();
    return '';
  });
  return JSON.parse(await loadedCore.requestBridgeHost(executable, JSON.stringify(request), confirm)) as T;
}

export function writeSettingsBackup(file: string, exportedAt: string, settings: CompanionSettings): Promise<void> {
  loadedCore ??= loadCore();
  return loadedCore.writeSettingsBackup(file, exportedAt, JSON.stringify(settings));
}

export async function readSettingsBackup(file: string): Promise<Partial<CompanionSettings>> {
  loadedCore ??= loadCore();
  return JSON.parse(await loadedCore.readSettingsBackup(file)) as Partial<CompanionSettings>;
}

export function startBridgeHelper(executable: string, args: string[], env: NodeJS.ProcessEnv | undefined, pipes: boolean[]) {
  loadedCore ??= loadCore();
  const variables = env && Object.fromEntries(
    Object.entries(env).filter((entry): entry is [string, string] => entry[1] !== undefined)
  );
  return loadedCore.startBridgeHelper(executable, args, variables, pipes);
}

export function runBridgeHelper(executable: string, args: string[], timeoutMs: number, maxBuffer: number): Promise<RustHelperOutput> {
  loadedCore ??= loadCore();
  return loadedCore.runBridgeHelper(executable, args, timeoutMs, maxBuffer);
}

export function beginBridgeQuery(executable: string, args: string[], timeoutMs: number, maxBuffer: number): Promise<RustHelperQuery> {
  loadedCore ??= loadCore();
  return loadedCore.beginBridgeQuery(executable, args, timeoutMs, maxBuffer);
}

export function openModsListener(
  port: number, allowMcp: boolean, host: (operation: string) => string
): RustModsListener {
  loadedCore ??= loadCore();
  return new loadedCore.ModsListener(port, allowMcp, host);
}

function loadCore(): RustCore {
  const relative = path.join('native', 'bridge-core', 'ds5-bridge-core.node');
  const packaged = process.resourcesPath && path.join(process.resourcesPath, relative);
  if (packaged && existsSync(packaged)) {
    return require(packaged) as RustCore;
  }
  if ((process as NodeJS.Process & { defaultApp?: boolean }).defaultApp
      || process.env.NODE_ENV === 'development' || process.env.VITEST === 'true') {
    for (const root of [path.resolve(__dirname, '..', '..', '..'), process.cwd()]) {
      const development = path.join(root, 'native', 'bridge-core', 'target', 'x86_64-pc-windows-msvc', 'release', 'ds5-bridge-core.node');
      if (existsSync(development)) return require(development) as RustCore;
    }
  }
  throw new Error('Companion Rust core is missing. Run npm run build:bridge-core from companion/.');
}

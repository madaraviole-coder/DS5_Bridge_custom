import { EventEmitter } from 'node:events';
import { ProtocolError, type BridgeAckPayload, type BridgeStatusPayload, type ReportProtocolVersion } from '../shared/protocol';
import { resolveBridgeDeviceHelperPath } from './bridge-device-helper';
import { openWinUsbHelper, type RustWinUsb } from './bridge-core';

type TransportResponse = {
  id: number;
  ok: true;
  report?: number[];
  path?: string;
  value?: unknown;
  protocolError?: { code: string; message: string; version?: ReportProtocolVersion };
} | {
  id: number;
  ok: false;
  error: string;
};

type OpenOptions = {
  retryTimeoutMs?: number;
  retryDelayMs?: number;
  devicePath?: string;
};

export type DeviceCommandOptions = {
  protocolMinor?: number;
  currentOrOlder?: boolean;
  deferredAckTimeoutMs?: number;
};

const DEFAULT_OPEN_RETRY_DELAY_MS = 50;
const REPORT_LENGTH = 64;

export class WinUsbCompanionTransport extends EventEmitter {
  private constructor(private readonly transport: RustWinUsb, readonly path: string) {
    super();
    setImmediate(() => { void this.listen(); });
  }

  static async open(options: OpenOptions = {}): Promise<WinUsbCompanionTransport> {
    const args = ['--companion-transport'];
    if (options.devicePath) args.push('--device-path', options.devicePath);
    const transport = await openWinUsbHelper(
      resolveBridgeDeviceHelperPath(), args,
      Math.max(0, options.retryTimeoutMs ?? 0),
      Math.max(1, options.retryDelayMs ?? DEFAULT_OPEN_RETRY_DELAY_MS)
    );
    return new WinUsbCompanionTransport(transport, transport.path);
  }

  async getFeatureReport(reportId: number, _length = REPORT_LENGTH): Promise<number[]> {
    const response = await this.request({ op: 'get', reportId: reportId & 0xff });
    if (!response.ok) {
      throw new Error(response.error);
    }
    if (!Array.isArray(response.report)) {
      throw new Error('WinUSB bridge helper did not return a report.');
    }
    return response.report;
  }

  readStatus(): Promise<BridgeStatusPayload> {
    return this.readDecoded({ op: 'status' });
  }

  readAck(currentOrOlder: boolean): Promise<BridgeAckPayload> {
    return this.readDecoded({ op: 'ack', currentOrOlder });
  }

  async sendCommandReport(
    commandId: number, sequence: number, value: number, extraPayload: ArrayLike<number> = [], protocolMinor?: number
  ): Promise<void> {
    const response = await this.request({
      op: 'command',
      command: commandPayload(commandId, sequence, value, extraPayload, protocolMinor)
    });
    if (!response.ok) throw new Error(response.error);
  }

  executeCommand(
    commandId: number, sequence: number, value: number, extraPayload: ArrayLike<number> = [],
    options: DeviceCommandOptions = {}
  ): Promise<BridgeAckPayload> {
    return this.readDecoded({
      op: 'execute',
      command: commandPayload(commandId, sequence, value, extraPayload, options.protocolMinor),
      currentOrOlder: options.currentOrOlder,
      deferredAckTimeoutMs: options.deferredAckTimeoutMs
    });
  }

  private async readDecoded<T>(request: Record<string, unknown>): Promise<T> {
    const response = await this.request(request);
    if (!response.ok) throw new Error(response.error);
    if (response.protocolError) {
      const { code, message, version } = response.protocolError;
      throw Object.assign(new ProtocolError(message, code), { reportProtocolVersion: version });
    }
    if (response.value === null || typeof response.value !== 'object') {
      throw new Error('WinUSB bridge helper did not return a decoded report.');
    }
    return response.value as T;
  }

  async sendFeatureReport(report: ArrayLike<number>): Promise<void> {
    await this.writeReport(report, 'set');
  }

  async write(report: ArrayLike<number>): Promise<void> {
    await this.writeReport(report, 'write');
  }

  close(): void {
    this.transport.close();
  }

  private async writeReport(report: ArrayLike<number>, op: 'set' | 'write'): Promise<void> {
    const response = await this.request({
      op,
      report: normalizeReport(report)
    });
    if (!response.ok) {
      throw new Error(response.error);
    }
  }

  private async request(payload: Record<string, unknown>): Promise<TransportResponse> {
    return JSON.parse(await this.transport.request(JSON.stringify(payload))) as TransportResponse;
  }

  private async listen(): Promise<void> {
    try {
      while (true) {
        const event = await this.transport.nextEvent();
        if (event == null) break;
        const { type, text } = JSON.parse(event) as { type: string; text: string };
        if (type === 'error') this.emit('error', new Error(text));
        else if (type === 'status') this.emit('status', text);
      }
    } finally {
      this.emit('close');
    }
  }
}

function commandPayload(commandId: number, sequence: number, value: number, extraPayload: ArrayLike<number>, protocolMinor?: number) {
  return {
    commandId: commandId & 0xff,
    sequence: sequence & 0xff,
    value: value & 0xffff,
    extraPayload: Array.from(
      { length: Math.min(extraPayload.length, REPORT_LENGTH - 11) }, (_, index) => extraPayload[index] & 0xff
    ),
    protocolMinor
  };
}

function normalizeReport(report: ArrayLike<number>): number[] {
  if (report.length !== REPORT_LENGTH) {
    throw new Error(`Expected ${REPORT_LENGTH} report bytes, received ${report.length}.`);
  }
  return Array.from({ length: REPORT_LENGTH }, (_, index) => report[index] & 0xff);
}

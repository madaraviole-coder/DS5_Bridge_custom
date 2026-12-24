import { beforeEach, describe, expect, it, vi } from 'vitest';
import { openWinUsbHelper } from './bridge-core';
import { WinUsbCompanionTransport } from './winusb-companion-transport';

vi.mock('./bridge-core', () => ({ openWinUsbHelper: vi.fn() }));
vi.mock('./bridge-device-helper', () => ({
  resolveBridgeDeviceHelperPath: () => 'ds5-bridge-device.exe'
}));

const open = vi.mocked(openWinUsbHelper);
const request = vi.fn();
const close = vi.fn();

describe('WinUSB Electron adapter', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    open.mockResolvedValue({
      path: 'winusb://bridge',
      request,
      nextEvent: async () => null,
      close
    });
  });

  it('opens the selected bridge with the same retry budget', async () => {
    const bridge = await WinUsbCompanionTransport.open({
      devicePath: 'winusb://selected', retryTimeoutMs: 250
    });
    expect(bridge.path).toBe('winusb://bridge');
    expect(open).toHaveBeenCalledWith(
      'ds5-bridge-device.exe', ['--companion-transport', '--device-path', 'winusb://selected'], 250, 50
    );
    bridge.close();
    expect(close).toHaveBeenCalledOnce();
  });

  it('preserves masked wire arguments and ACK compatibility', async () => {
    const bridge = await WinUsbCompanionTransport.open();
    request.mockResolvedValueOnce('{"ok":true}');
    await bridge.sendCommandReport(257, 259, -2, [256, 257], 24);
    expect(JSON.parse(request.mock.calls[0][0])).toEqual({
      op: 'command',
      command: { commandId: 1, sequence: 3, value: 65534, extraPayload: [0, 1], protocolMinor: 24 }
    });
    request.mockResolvedValueOnce('{"ok":true,"value":{"resultCode":0}}');
    await expect(bridge.readAck(true)).resolves.toEqual({ resultCode: 0 });
    expect(JSON.parse(request.mock.calls[1][0])).toEqual({ op: 'ack', currentOrOlder: true });
  });

  it('preserves decoded errors and validates feature report length', async () => {
    const bridge = await WinUsbCompanionTransport.open();
    request.mockResolvedValueOnce(JSON.stringify({
      ok: true, protocolError: { code: 'bad-version', message: 'Firmware update required.', version: { major: 1, minor: 24 } }
    }));
    await expect(bridge.readStatus()).rejects.toMatchObject({
      code: 'bad-version', reportProtocolVersion: { major: 1, minor: 24 }
    });
    await expect(bridge.write(new Array<number>(63).fill(0))).rejects.toThrow('Expected 64 report bytes');
  });
});

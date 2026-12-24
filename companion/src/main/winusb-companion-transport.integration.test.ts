import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { WinUsbCompanionTransport } from './winusb-companion-transport';
import { openWinUsbHelper, startBridgeHelper, type RustWinUsb } from './bridge-core';

type TransportConstructor = new (
  helper: RustWinUsb,
  path: string
) => WinUsbCompanionTransport;

const fakeHelperPath = fileURLToPath(new URL('./test-fixtures/fake-winusb-helper.cjs', import.meta.url));
const liveTransports: WinUsbCompanionTransport[] = [];

async function createFakeTransport(): Promise<WinUsbCompanionTransport> {
  const helper = await openWinUsbHelper(process.execPath, [fakeHelperPath]);
  const Transport = WinUsbCompanionTransport as unknown as TransportConstructor;
  const transport = new Transport(helper, helper.path);
  liveTransports.push(transport);
  return transport;
}

async function waitForClose(transport: WinUsbCompanionTransport): Promise<void> {
  await new Promise<void>((resolve) => {
    transport.once('close', resolve);
  });
}

describe('WinUsbCompanionTransport integration', () => {
  afterEach(() => {
    while (liveTransports.length > 0) {
      liveTransports.pop()?.close();
    }
  });

  it('matches concurrent helper responses by request id across real stdio chunking', async () => {
    const transport = await createFakeTransport();
    const statuses: string[] = [];
    transport.on('status', (line) => statuses.push(line));

    const delayed = transport.getFeatureReport(0x11);
    const chunked = transport.getFeatureReport(0x12);
    const write = transport.write(new Array<number>(64).fill(0).map((_, index) => 0x100 + index));

    await expect(chunked).resolves.toEqual(new Array<number>(64).fill(0).map((_, index) => (0x12 + index) & 0xff));
    await expect(delayed).resolves.toEqual(new Array<number>(64).fill(0).map((_, index) => (0x11 + index) & 0xff));
    await expect(write).resolves.toBeUndefined();
    expect(statuses).toContain('status: fake winusb helper ready');
  });

  it('rejects an in-flight request when the real helper process exits', async () => {
    const transport = await createFakeTransport();
    const closed = waitForClose(transport);

    const pending = transport.getFeatureReport(0xee);

    await expect(pending).rejects.toThrow('WinUSB bridge helper exited (42)');
    await closed;
    await expect(transport.getFeatureReport(1)).rejects.toThrow('WinUSB bridge helper is not running');
  });

  it('reports a controlled startup failure with the helper message', async () => {
    await expect(openWinUsbHelper(process.execPath, [fakeHelperPath, '--missing']))
      .rejects.toThrow('DS5 Bridge WinUSB interface was not found');
  });

  it('rejects an invalid ready frame', async () => {
    await expect(openWinUsbHelper(process.execPath, [fakeHelperPath, '--bad-ready']))
      .rejects.toThrow('invalid ready response');
  });

  it('forwards malformed output and still completes the matching request', async () => {
    const transport = await createFakeTransport();
    const errors: Error[] = [];
    transport.on('error', (error: Error) => errors.push(error));
    const failure = new Promise<void>((resolve) => { transport.once('error', () => resolve()); });
    const reading = transport.getFeatureReport(0xd0);
    await failure;
    await expect(reading).resolves.toHaveLength(64);
    expect(errors).toHaveLength(1);
  });

  it('times out one request without affecting subsequent requests', async () => {
    const transport = await createFakeTransport();
    await expect(transport.getFeatureReport(0xd1)).rejects.toThrow('request timed out');
    await expect(transport.getFeatureReport(0x01)).resolves.toHaveLength(64);
  });

  it('preserves native transport errors and accepts atomic command responses', async () => {
    const transport = await createFakeTransport();
    await expect(transport.getFeatureReport(0xd2)).rejects.toThrow('bridge unplugged');
    await expect(transport.executeCommand(0x100, 0x101, 12)).resolves.toMatchObject({
      commandId: 0, commandSequence: 1, resultCode: 0
    });
  });

  it('closes active requests before tearing down the child', async () => {
    const transport = await createFakeTransport();
    const closed = waitForClose(transport);
    const pending = transport.getFeatureReport(0xd1);
    transport.close();
    await expect(pending).rejects.toThrow('WinUSB bridge helper closed');
    await closed;
  });

  it('supervises a streaming helper and drains its output before exit', async () => {
    const helper = await startBridgeHelper(process.execPath, [
      '-e', 'process.stdin.once("data", (chunk) => process.stdout.write(chunk)); process.stdin.resume();'
    ], undefined, [true, true, true]);
    try {
      await helper.write(Buffer.from('pipe response'));
      await helper.end();
      const output: Buffer[] = [];
      let event = await helper.nextEvent();
      while (event && event.kind !== 'exit') {
        if (event.kind === 'stdout' && event.bytes) output.push(event.bytes);
        event = await helper.nextEvent();
      }
      expect(event?.code).toBe(0);
      expect(Buffer.concat(output).toString()).toBe('pipe response');
    } finally {
      helper.kill('SIGKILL');
    }
  });
});

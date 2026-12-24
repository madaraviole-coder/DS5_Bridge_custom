import type { HidDeviceSummary } from '../shared/types';
import { resolveBridgeDeviceHelperPath } from './bridge-device-helper';
import { beginBridgeQuery, type RustHelperQuery } from './bridge-core';

const DISCOVERY_TIMEOUT_MS = 2500;

export class HidDiscoveryClient {
  private readonly requests = new Set<Promise<RustHelperQuery>>();

  async listDevices(): Promise<HidDeviceSummary[]> {
    const request = beginBridgeQuery(
      resolveBridgeDeviceHelperPath(), ['--list-hid-devices'], DISCOVERY_TIMEOUT_MS, 2 * 1024 * 1024
    );
    this.requests.add(request);
    try {
      const result = await (await request).result();
      if (result.code !== 0) throw new Error(result.stderr.trim() || result.error || 'The Rust HID helper exited.');
      const devices: unknown = JSON.parse(result.stdout);
      if (!Array.isArray(devices)) {
        throw new Error('The Rust host did not return a HID device list.');
      }
      return devices as HidDeviceSummary[];
    } finally {
      this.requests.delete(request);
    }
  }

  stop(): void {
    for (const request of this.requests) void request.then((query) => query.cancel(), () => undefined);
    this.requests.clear();
  }
}

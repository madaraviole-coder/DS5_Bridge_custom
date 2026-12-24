import { requestBridgeHost } from './bridge-host-request';

export interface WakeOnLanResult {
  ok: boolean;
  message: string;
}

export async function sendWakeOnLan(
  macAddress: string,
  broadcastAddress = '255.255.255.255',
  port = 9
): Promise<WakeOnLanResult> {
  try {
    return await requestBridgeHost({ operation: 'wake-on-lan', macAddress, broadcastAddress, port });
  } catch (error) {
    return { ok: false, message: error instanceof Error ? error.message : String(error) };
  }
}

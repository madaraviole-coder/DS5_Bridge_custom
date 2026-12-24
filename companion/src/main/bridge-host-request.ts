import { resolveBridgeDeviceHelperPath } from './bridge-device-helper';
import { runBridgeHost } from './bridge-core';

export function requestBridgeHost<T>(request: object, enterBootloader?: () => Promise<void>): Promise<T> {
  return runBridgeHost(resolveBridgeDeviceHelperPath(), request, enterBootloader);
}

import type { BridgeDeviceInfo, BridgeIdentityRecord, CompanionSettings } from '../shared/types';

import { invokeBridgeCore } from './bridge-core';

type BridgeIdentities = CompanionSettings['bridgeIdentities'];

export function sameBridgePath(left: string | null | undefined, right: string | null | undefined): boolean {
  return Boolean(left && right && left.toLowerCase() === right.toLowerCase());
}

export function isBridgeOnlyPath(path: string | null | undefined): boolean {
  return Boolean(path && /vid_1209.*pid_db08/i.test(path));
}

export function bridgeIdentityContainers(identity: BridgeIdentityRecord | undefined): string[] {
  return invokeBridgeCore('connection.containers', { identity });
}

export function uniqueIdForContainer(containerId: string | null, identities: BridgeIdentities): string | null {
  return invokeBridgeCore('connection.lookup', { containerId, identities });
}

export function claimBridgeContainer(
  identities: BridgeIdentities, uniqueId: string, containerId: string, bridgeOnly: boolean
): BridgeIdentities | null {
  return invokeBridgeCore('connection.claim', { identities, uniqueId, containerId, bridgeOnly });
}

export function orderBridgesByIdentity<T extends BridgeCensusRow>(
  census: readonly T[], identities: BridgeIdentities, uniqueIdFor: (bridge: T) => string | null
): T[] {
  const indices = invokeBridgeCore<number[]>('connection.order', {
    census, identities, uniqueIds: census.map(uniqueIdFor), collation: localeOrder(census)
  });
  return indices.map((index) => census[index]!);
}

export function uniquePhysicalBridges(census: readonly BridgeDeviceInfo[]): BridgeDeviceInfo[] {
  return invokeBridgeCore('connection.deduplicate', { census });
}

export interface BridgeCensusRow {
  readonly path: string;
  readonly containerId: string | null;
  /** The board ID a bridge-only receiver reports as its USB serial. */
  readonly uniqueId?: string | null;
}


export function uniqueIdForCensusRow(
  row: BridgeCensusRow, identities: BridgeIdentities, activePath: string | null, activeUniqueId: string | null
): string | null {
  return invokeBridgeCore('connection.rowIdentity', { row, identities, activePath, activeUniqueId });
}

export interface BridgeDeviceProjection {
  readonly census: readonly BridgeCensusRow[];
  readonly identities: BridgeIdentities;
  readonly selectedPath: string | null;
  readonly selectedUniqueId: string | null;
  /** The connected bridge's path and the ID its firmware reported. */
  readonly activePath: string | null;
  readonly activeUniqueId: string | null;
}


export function projectBridgeDevices(input: BridgeDeviceProjection): BridgeDeviceInfo[] {
  return invokeBridgeCore('connection.project', { ...input, collation: localeOrder(input.census) });
}

// Preserve Electron’s locale collation when ranking unknown paths and containers.
function localeOrder(census: readonly BridgeCensusRow[]): number[] {
  const keys = census.map((row, index) => ({ key: row.containerId ?? row.path.toLowerCase(), index }));
  keys.sort((left, right) => left.key.localeCompare(right.key));
  const ranks = new Array<number>(keys.length);
  let rank = 0;
  for (const [index, item] of keys.entries()) {
    if (index > 0 && keys[index - 1]!.key.localeCompare(item.key) !== 0) rank += 1;
    ranks[item.index] = rank;
  }
  return ranks;
}

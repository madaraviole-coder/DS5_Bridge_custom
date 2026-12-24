import { randomBytes } from 'node:crypto';
import { createWakeConfiguration, invokeBridgeCore, workflowCallback } from './bridge-core';
import { ACK_RESULT } from '../shared/protocol';
import type {
  WakeOnLanConfigurationInput,
  WakeOnLanMetadata,
  WakeOnLanStage,
  WakeOnLanTarget
} from '../shared/wake-on-lan-types';
import {
  WOL_COUNTRIES,
  wakeOnLanCountriesForProtocol,
  wakeOnLanSupported,
  type WakeOnLanWireStatus
} from '../shared/wake-on-lan-protocol';
import {
  WAKE_ON_LAN_CONNECTION_LOST_MESSAGE,
  WAKE_ON_LAN_DISCOVERY_FAILED_MESSAGE,
  WAKE_ON_LAN_RADIO_RESTART_MESSAGE,
  WAKE_ON_LAN_RETIRED_REGION_MESSAGE
} from '../shared/wake-on-lan-result';
import type { WakeOnLanTargetsPort } from './wake-on-lan-targets';

// Ported from Kitsune Input's Wake-on-LAN service, for the one bridge the app
// is connected to. An enabled DS5 Bridge arms itself when the PC leaves the
// USB bus, so nothing here runs at sleep or shutdown.

export interface WakeOnLanBridgeSession {
  /** The bridge's hardware ID; operations stop if it changes. */
  bridgeId: string;
  protocolVersion: string | null;
  controllerConnected: boolean;
}

export interface WakeOnLanServicePorts {
  session(): WakeOnLanBridgeSession | null;
  /** The 64-byte Wake-on-LAN status report. */
  read(bridgeId?: string): Promise<number[]>;
  /** Sends one Wake-on-LAN opcode; rejects unless the bridge ACKs it OK. */
  send(operation: number, payload: Uint8Array, bridgeId?: string): Promise<void>;
  targets: WakeOnLanTargetsPort;
  now(): number;
  delay(milliseconds: number): Promise<void>;
  identifier?(): number;
}

/** Only fixed application messages, never transport text or user input. */
export class WakeOperationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'WakeOperationError';
  }
}

/** A non-OK companion ACK for a Wake-on-LAN opcode, as a fixed message. */
export function wakeOnLanAckError(resultCode: number): WakeOperationError {
  switch (resultCode) {
    case ACK_RESULT.ERR_BUSY:
      // The bridge needs no controller link, no pairing window and a few quiet seconds.
      return new WakeOperationError('The bridge is busy. Turn off the controller, wait a few seconds, then try again.');
    case ACK_RESULT.ERR_INVALID_VALUE:
      return new WakeOperationError('The bridge rejected the network settings.');
    case ACK_RESULT.ERR_PERSISTENCE_FAILED:
      return new WakeOperationError('The bridge could not save or erase its network configuration.');
    case ACK_RESULT.ERR_BAD_VERSION:
    case ACK_RESULT.ERR_UNKNOWN_COMMAND:
      return new WakeOperationError('Update this bridge’s firmware to use Wake-on-LAN.');
    default:
      return new WakeOperationError('The bridge did not accept the wake operation.');
  }
}

export {
  WAKE_ON_LAN_CONNECTION_LOST_MESSAGE,
  WAKE_ON_LAN_DISCOVERY_FAILED_MESSAGE,
  WAKE_ON_LAN_RADIO_RESTART_MESSAGE,
  WAKE_ON_LAN_RETIRED_REGION_MESSAGE
};

type Operation = { transaction: number; started: number; stage: WakeOnLanStage; cancelled: boolean };

export function operationStage(operation: WakeOnLanStage | null, bridge: WakeOnLanStage): WakeOnLanStage {
  return invokeBridgeCore('wake.present', { action: 'stage', operation, bridge });
}

/** USB-only control plane. Firmware owns the saved network and all radio activity. */
export class WakeOnLanService {
  private readonly configuration = createWakeConfiguration();

  constructor(private readonly ports: WakeOnLanServicePorts) {}

  stop(): void { this.configuration.stop(); }

  /** Cached unless refresh is true. */
  listTargets(refresh = false): Promise<WakeOnLanTarget[]> { return this.ports.targets.list(refresh); }

  async get(): Promise<WakeOnLanMetadata> {
    const session = this.ports.session();
    if (!session) return this.metadata(null, null);
    if (!wakeOnLanSupported(session.protocolVersion)) return this.metadata(session, null);
    try {
      // Load the adapter list first so a cold start reports ownership.
      await this.ports.targets.list(false).catch(() => undefined);
      const status = await this.read(session.bridgeId);
      return this.metadata(this.ports.session(), status);
    } catch (error) {
      throw this.sanitized(error, 'Could not read the wake settings. Reopen Settings to try again.');
    }
  }

  async configure(input: WakeOnLanConfigurationInput): Promise<WakeOnLanMetadata> {
    if (!input || typeof input !== 'object') throw new Error('Invalid Wake-on-LAN configuration.');
    // Node-API converts lone UTF-16 surrogates to U+FFFD before Rust sees a string.
    if (typeof input.ssid === 'string' && !input.ssid.includes('\0') && /[\ud800-\udfff]/u.test(input.ssid)) {
      throw new Error('The network name must contain 1 to 32 valid UTF-8 bytes.');
    }
    const wire = await this.configuration.configure(this.host(), this.identifier(), input, WOL_COUNTRIES);
    return this.metadata(this.ports.session(), JSON.parse(wire) as WakeOnLanWireStatus);
  }

  setEnabled(enabled: boolean): Promise<WakeOnLanMetadata> {
    if (typeof enabled !== 'boolean') return Promise.reject(new Error('The enabled setting must be a boolean.'));
    return this.mutateSaved(enabled);
  }

  forget(): Promise<WakeOnLanMetadata> { return this.mutateSaved(); }

  cancel(): Promise<void> {
    return this.configuration.cancel(this.host());
  }

  private async mutateSaved(enabled?: boolean): Promise<WakeOnLanMetadata> {
    const wire = JSON.parse(await this.configuration.mutate(this.host(), enabled)) as WakeOnLanWireStatus;
    return this.metadata(this.ports.session(), wire);
  }

  private host() {
    return workflowCallback(async (operation, input) => {
      switch (operation) {
        case 'session':
          return this.ports.session();
        case 'now':
          return this.ports.now();
        case 'delay':
          return this.ports.delay(input as number);
        case 'read':
          return this.read(input as string);
        case 'refreshOwnership':
          await this.ports.targets.list(true);
          return;
        case 'owns':
          return this.ports.targets.owns(input as string);
        case 'send': {
          const { bridgeId, opcode, payload } = input as { bridgeId: string; opcode: number; payload: number[] };
          this.capture(bridgeId);
          const bytes = Uint8Array.from(payload);
          payload.fill(0);
          try {
            await this.ports.send(opcode, bytes, bridgeId);
          } finally {
            bytes.fill(0);
          }
          return;
        }
        default:
          throw new Error('Unknown wake operation.');
      }
    }, (error) => error instanceof WakeOperationError);
  }

  private async read(bridgeId: string): Promise<WakeOnLanWireStatus> {
    this.capture(bridgeId);
    const raw = await this.ports.read(bridgeId);
    this.capture(bridgeId);
    return invokeBridgeCore('wake.decodeStatus', { report: raw, countries: WOL_COUNTRIES });
  }

  /** The connected bridge, which must still be `expected` when one is given. */
  private capture(expected: string | null): WakeOnLanBridgeSession {
    const session = this.ports.session();
    if (!session || (expected !== null && session.bridgeId !== expected)) {
      throw new WakeOperationError(WAKE_ON_LAN_CONNECTION_LOST_MESSAGE);
    }
    if (!wakeOnLanSupported(session.protocolVersion)) {
      throw new WakeOperationError('Update this bridge’s firmware to use Wake-on-LAN.');
    }
    return { ...session };
  }

  private metadata(session: WakeOnLanBridgeSession | null, wire: WakeOnLanWireStatus | null): WakeOnLanMetadata {
    const operation = JSON.parse(this.configuration.status()) as Operation | null;
    const owned = wire?.configured && this.ports.targets.ownershipKnown()
      ? this.ports.targets.owns(wire.targetMac) : null;
    return invokeBridgeCore('wake.present', {
      session,
      wire,
      operation,
      owned,
      countries: wire ? wakeOnLanCountriesForProtocol(session?.protocolVersion ?? null) : [],
      now: this.ports.now()
    });
  }

  private identifier(): number { return this.ports.identifier?.() || randomBytes(4).readUInt32LE() || 1; }

  private sanitized(error: unknown, fallback: string): WakeOperationError {
    // Never pass transport or driver text through: it can contain request data.
    return error instanceof WakeOperationError ? error : new WakeOperationError(fallback);
  }

}

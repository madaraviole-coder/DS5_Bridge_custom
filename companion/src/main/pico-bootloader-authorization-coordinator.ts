import { randomBytes } from 'node:crypto';
import { bridgeBootloaderPayload, enterBridgeBootloader, workflowCallback } from './bridge-core';
import {
  COMMAND_ID,
  REPORT_ID,
  REPORT_LENGTH,
  parseBootloaderAuthorizationReport,
  parseDeviceIdentityReport
} from '../shared/protocol';
import type {
  BootloaderAuthorizationPayload,
  BridgeAckPayload
} from '../shared/protocol';
import type { BootloaderConfirmationPresentation } from '../shared/types';
import type {
  BootloaderAuthorizationKeyRecord,
  BootloaderAuthorizationStorePort
} from './bootloader-authorization-store';

// Ported from Kitsune Input. Entering BOOTSEL from the app needs this
// computer's enrolled key (an HMAC over a fresh single-use bridge challenge)
// and a random eight-button sequence entered on the connected controller, so
// no other program on the PC can put the bridge into flash mode on its own.

export interface PicoBootloaderAuthorizationCommandOptions {
  throwOnCommandError?: boolean;
  extraPayload?: ArrayLike<number>;
  allowAckTransportLoss?: boolean;
}

export interface PicoBootloaderAuthorizationPorts {
  store?: BootloaderAuthorizationStorePort;
  /** The bridge's companion protocol, read even from incompatible firmware. */
  firmwareProtocolVersion(): Promise<{ major: number; minor: number }>;
  readFeatureReport(reportId: number, length: number): Promise<number[]>;
  sendCommand(
    commandId: number,
    value: number,
    options?: PicoBootloaderAuthorizationCommandOptions
  ): Promise<BridgeAckPayload>;
  showConfirmation(presentation: BootloaderConfirmationPresentation): void;
  hideConfirmation(): void;
  confirmationCancelled(): boolean;
  delay(milliseconds: number): Promise<void>;
  now(): number;
}

export class PicoBootloaderAuthorizationCoordinator {
  constructor(private readonly ports: PicoBootloaderAuthorizationPorts) {}

  async enter(): Promise<void> {
    let bridgeId = '';
    let key: BootloaderAuthorizationKeyRecord | null = null;
    let challenge: BootloaderAuthorizationPayload | null = null;
    const readAuthorization = async () => {
      const report = await this.readAuthorizationReport();
      return {
        authorizedForHost: Boolean(key && report.authorized && keyIdsEqual(key.keyId, report.keyId)),
        enrollmentPending: report.enrollmentPending,
        enrollmentPhysicallyConfirmed: report.enrollmentPhysicallyConfirmed,
        bootloaderEntryConfirmationPending: report.bootloaderEntryConfirmationPending,
        bootloaderEntryPhysicallyConfirmed: report.bootloaderEntryPhysicallyConfirmed,
        confirmationRemainingMs: report.confirmationRemainingMs,
        confirmationSequence: report.confirmationSequence,
        confirmationProgress: report.confirmationProgress,
        confirmationMistakes: report.confirmationMistakes
      };
    };
    await enterBridgeBootloader(workflowCallback(async (operation, data) => {
      switch (operation) {
        case 'version':
          return this.ports.store ? this.ports.firmwareProtocolVersion() : null;
        case 'enterLegacy':
          return this.ports.sendCommand(COMMAND_ID.ENTER_BOOTLOADER, 0, { allowAckTransportLoss: true });
        case 'selectAuthorization': {
          const identity = parseDeviceIdentityReport(
            await this.ports.readFeatureReport(REPORT_ID.DEVICE_IDENTITY, REPORT_LENGTH)
          );
          if (!identity.bridgeId) throw new Error('The Pico did not provide its unique hardware ID.');
          bridgeId = identity.bridgeId;
          const authorization = await this.readAuthorizationReport();
          key = this.ports.store!.get(bridgeId);
          return {
            authorizedForHost: Boolean(key && authorization.authorized && keyIdsEqual(key.keyId, authorization.keyId)),
            bootloaderEntryPhysicallyConfirmed: authorization.bootloaderEntryPhysicallyConfirmed
          };
        }
        case 'readAuthorization':
          return readAuthorization();
        case 'enrollBegin': {
          key = { keyId: Array.from(randomBytes(4)), secret: randomBytes(32) };
          const payload = Buffer.concat([Buffer.from(key.keyId), key.secret]);
          try {
            return await this.ports.sendCommand(COMMAND_ID.BOOTLOADER_AUTH_ENROLL_BEGIN, 0, {
              extraPayload: payload, throwOnCommandError: false
            });
          } finally {
            payload.fill(0);
          }
        }
        case 'enrollCommit':
          return this.ports.sendCommand(COMMAND_ID.BOOTLOADER_AUTH_ENROLL_COMMIT, 0, { throwOnCommandError: false });
        case 'saveKey':
          try {
            this.ports.store!.set(bridgeId, key!);
          } catch (error) {
            const reason = error instanceof Error ? error.message : String(error);
            throw new Error('The Pico accepted the new authorization, but this computer could not save it (' + reason + '). Try again to enroll this computer.');
          }
          return;
        case 'requestChallenge':
          return this.ports.sendCommand(COMMAND_ID.BOOTLOADER_AUTH_CHALLENGE, 0, { throwOnCommandError: false });
        case 'selectChallenge':
          challenge = await this.readAuthorizationReport();
          return {
            active: challenge.challengeActive,
            remainingMs: challenge.challengeRemainingMs,
            keyMatches: Boolean(key && keyIdsEqual(key.keyId, challenge.keyId))
          };
        case 'entryBegin':
          return this.sendAuthenticatedCommand(bridgeId, key!, challenge!, COMMAND_ID.BOOTLOADER_AUTH_PHYSICAL_BEGIN, {
            throwOnCommandError: false
          });
        case 'enterAuthenticated':
          return this.sendAuthenticatedCommand(bridgeId, key!, challenge!, COMMAND_ID.ENTER_BOOTLOADER, {
            allowAckTransportLoss: true, throwOnCommandError: false
          });
        case 'cancel':
          return this.ports.sendCommand(COMMAND_ID.BOOTLOADER_AUTH_CONFIRMATION_CANCEL, 0, { throwOnCommandError: false });
        case 'show':
          return this.ports.showConfirmation(data as BootloaderConfirmationPresentation);
        case 'hide':
          return this.ports.hideConfirmation();
        case 'isCancelled':
          return this.ports.confirmationCancelled();
        case 'delay':
          return this.ports.delay(data as number);
        case 'now':
          return this.ports.now();
        default:
          throw new Error('Unknown bootloader operation.');
      }
    }, () => true));
  }

  private async sendAuthenticatedCommand(
    bridgeUniqueId: string,
    key: BootloaderAuthorizationKeyRecord,
    challenge: BootloaderAuthorizationPayload,
    commandId: number,
    options: PicoBootloaderAuthorizationCommandOptions = {}
  ): Promise<BridgeAckPayload> {
    const payload = bridgeBootloaderPayload(
      key.secret, Buffer.from(bridgeUniqueId, 'hex'), Buffer.from(challenge.nonce),
      Buffer.from(key.keyId), challenge.challengeId, commandId
    );
    try {
      return await this.ports.sendCommand(commandId, 0, { ...options, extraPayload: payload });
    } finally {
      payload.fill(0);
    }
  }

  private async readAuthorizationReport(): Promise<BootloaderAuthorizationPayload> {
    return parseBootloaderAuthorizationReport(
      await this.ports.readFeatureReport(REPORT_ID.BOOTLOADER_AUTHORIZATION, REPORT_LENGTH)
    );
  }

}

function keyIdsEqual(left: ArrayLike<number>, right: ArrayLike<number>): boolean {
  if (left.length !== 4 || right.length !== 4) return false;
  let difference = 0;
  for (let index = 0; index < 4; index += 1) {
    difference |= (left[index] & 0xff) ^ (right[index] & 0xff);
  }
  return difference === 0;
}

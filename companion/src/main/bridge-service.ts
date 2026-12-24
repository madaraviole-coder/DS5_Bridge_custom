import { EventEmitter } from 'node:events';
import { promises as fsPromises } from 'node:fs';
import path from 'node:path';
import {
  ACK_RESULT,
  AUDIO_DEBUG_EVENT,
  COMMAND_ID,
  PROTOCOL_MAJOR,
  PROTOCOL_MINOR,
  REPORT_ID,
  REPORT_LENGTH,
  CHORD_FUNCTION_EVENT_BASE,
  MAX_CHORD_ASSIGNMENTS,
  ProtocolError,
  bluetoothAddressPayload,
  buildChordBindingsPayload,
  isChordBindingAllowed,
  parseAudioDebugReport,
  parseAudioStatsReport,
  parseAudioStatusReport,
  parseDeviceIdentityReport,
  parseTriggerTraceReport,
  parseFeedbackTraceReport,
  parseFirmwareLogReport,
  parseCompanionInputReport,
  parseResetEvidenceReport,
  readReportProtocolVersion,
  SHORTCUT_EVENT,
  buildButtonRemapPayload,
  buildTouchpadZonePayload,
  buildTurboConfigPayload,
  normalizeChordControllerSettingStepPercent,
  normalizeBridgePresetId
} from '../shared/protocol';
import {
  DEFAULT_TOUCHPAD_SETTINGS,
  GESTURE_WINDOWS_SHORTCUTS,
  parseCustomKeysString,
  touchpadTargetToProtocolId,
  type TouchpadGesture,
  type TouchpadSettings
} from '../shared/touchpad-gestures';
import type {
  AdaptiveTriggerPreviewEffect,
  AudioReactiveHapticsConfig,
  AudioReactiveHapticsSource,
  AudioDebugEventPayload,
  AudioDebugStatsPayload,
  BridgeAckPayload,
  BridgePresetId,
  ChordAssignment,
  ChordFunction,
  RemapButtonId,
  HostPersonaMode,
  LightbarBatteryMode,
  AudioStatusPayload,
  TriggerTraceEventPayload,
  FeedbackTraceEventPayload,
  BridgeStatusPayload,
  CompanionDeviceIdentityPayload,
  MuteButtonMode,
  MuteKeyboardBehavior,
  PollingRateMode,
  ReportProtocolVersion,
  ResetEvidencePayload,
  ShortcutEvent,
  StickInputPreviewPayload,
  TriggerTestMode,
  TriggerTestTarget
} from '../shared/protocol';
import type {
  BootloaderConfirmationPresentation,
  BridgeDiagnostics,
  BridgeSnapshot,
  CompanionSettings,
  AudioHapticsSession,
  HostPersonaTransition,
  HidDeviceSummary,
  UiLocalePreference,
  UiScalePercent,
  UiTextScalePercent,
  UiThemePreset,
  WindowsDeviceCleanupResult,
  BridgeDeviceCensus,
  TurboSettings,
  ActiveGameInfo,
  GameProfile,
  RunningProcessInfo,
  GyroSettings,
  StickCurveSettings,
  MultiActionsSettings,
  VirtualCursorSettings,
  PcWakeSettings,
  ModsServerSettings,
} from '../shared/types';
import { GameProfileMonitor, type ForegroundProcessEvent } from './game-profile-monitor';
import {
  AudioHapticsSessionMonitor,
  MicKeepaliveEngine,
  SystemAudioHapticsEngine,
  playBridgeHapticsTestPattern,
  playBridgeSpeakerTestTone,
  getDefaultRenderEndpointStatus,
  setDefaultRenderBridgeEndpoint,
  setAudioHelperBridgeTarget,
  type BridgeCensus,
  type BridgeCensusEntry,
  type DefaultRenderEndpointStatus,
  type SystemAudioHapticsConfig
} from './audio-helper';
import type { BootloaderAuthorizationStorePort } from './bootloader-authorization-store';
import { BridgeCensusClient, type BridgeCensusPort } from './bridge-census-client';
import { claimBridgeContainer, isBridgeOnlyPath, projectBridgeDevices, uniqueIdForCensusRow } from './bridge-order';
import { CompanionDebugConfig } from './debug-config';
import { PicoBootloaderAuthorizationCoordinator } from './pico-bootloader-authorization-coordinator';
import { createBridgePolling, invokeBridgeCore, repairWindowsDevices, workflowCallback } from './bridge-core';
import { HidDiscoveryClient } from './hid-discovery-client';
import {
  SettingsStore,
  DEFAULT_TURBO_SETTINGS,
  normalizeUiLocalePreference,
  normalizeUiScalePercent,
  normalizeUiTextScalePercent,
  normalizeUiThemePreset
} from './settings-store';
import { WinUsbCompanionTransport } from './winusb-companion-transport';
import {
  WakeOnLanService, WakeOperationError, WAKE_ON_LAN_CONNECTION_LOST_MESSAGE,
  wakeOnLanAckError, type WakeOnLanBridgeSession
} from './wake-on-lan-service';
import { WindowsWakeOnLanTargets, type WakeOnLanTargetsPort } from './wake-on-lan-targets';
import { WakeOnLanReadinessService } from './wake-on-lan-readiness';
import { KeyboardInputHelper, type KeyboardInputPort } from './keyboard-input-helper';
import type {
  WakeOnLanConfigurationInput,
  WakeOnLanMetadata,
  WakeOnLanReadiness,
  WakeOnLanTarget
} from '../shared/wake-on-lan-types';

// A queued Wake-on-LAN command is ACKed on the firmware's next main-loop pass;
// saving waits for a flash sector erase and program.
const WAKE_ON_LAN_ACK_TIMEOUT_MS = 1500;
const AUDIO_STATUS_READ_INTERVAL_MS = 500;
const AUDIO_DEBUG_READ_INTERVAL_MS = 500;
const TRIGGER_TRACE_READ_INTERVAL_MS = 250;
const FEEDBACK_TRACE_READ_INTERVAL_MS = 250;
// Kitsune Input's bridge registry interval. A census is a line from the
// resident census helper, so the bridge list keeps up with hot-plugs and with
// the bridge reattaching each time a controller connects or disconnects.
const BRIDGE_CENSUS_INTERVAL_MS = 2000;
// While censuses fall back to a helper process each, they keep 1.x's pace.
const ONE_SHOT_BRIDGE_CENSUS_INTERVAL_MS = 10000;
// The selected bridge leaves USB for a moment whenever it changes persona or a
// controller connects, disconnects or is swapped. Until it has been gone this
// long, the selection stays on it and no other bridge takes its place.
const SELECTED_BRIDGE_REATTACH_GRACE_MS = 12000;
const AUDIO_DEBUG_DIAGNOSTICS_ENABLED = CompanionDebugConfig.audioDebugDiagnosticsEnabled;
const TRIGGER_TRACE_DIAGNOSTICS_ENABLED = CompanionDebugConfig.triggerTraceDiagnosticsEnabled;
const FEEDBACK_TRACE_DIAGNOSTICS_ENABLED = CompanionDebugConfig.feedbackTraceDiagnosticsEnabled;
const MIC_KEEPALIVE_ENABLED = CompanionDebugConfig.micKeepaliveEnabled;
const SYSTEM_AUDIO_HAPTICS_RETRY_MS = 5000;
const SYSTEM_AUDIO_HAPTICS_MAX_RETRY_MS = 30000;
const SYSTEM_AUDIO_HAPTICS_STABLE_MS = 10000;
const SYSTEM_AUDIO_HAPTICS_APP_CHECK_MS = 1000;
// SET_LIGHTBAR_COLOR flags byte: save the color without replacing a game's.
const TEST_HAPTICS_ENDPOINT_WAIT_MS = 5000;
const TEST_HAPTICS_ENDPOINT_RETRY_MS = 250;
const TEST_HAPTICS_SWITCHING_MESSAGE =
  'Haptics test could not start while switching controller modes. Wait for the controller to reconnect, then try again.';
const TEST_HAPTICS_ENDPOINT_UNAVAILABLE_MESSAGE =
  'The controller audio endpoint is unavailable. Close any games using the controller and try again.';
const TEST_HAPTICS_ENDPOINT_DISABLED_MESSAGE =
  'The controller audio device is disabled in Windows. Enable it under Sound settings > More sound settings, then try again.';
const TEST_HAPTICS_FAILED_MESSAGE =
  'Haptics test failed. Close any games using the controller and try again. If it still fails, reconnect the controller.';
const SYSTEM_AUDIO_HAPTICS_BYPASS_RETRY_MS = 2000;
const AUDIO_HAPTICS_SESSION_CACHE_MS = 2500;
const LOW_BATTERY_PERCENT = 20;
// The battery level arrives a moment after the controller connects; the
// connect toast waits this long for it before going out without it.
const CONNECT_TOAST_BATTERY_WAIT_MS = 3000;
const BUNDLED_FIRMWARE_VERSION = '2.1.0';
const MIN_SUPPORTED_FIRMWARE_VERSION = '1.6.1';
const FIRMWARE_UPDATE_REQUIRED_MESSAGE = `Firmware ${MIN_SUPPORTED_FIRMWARE_VERSION} update required`;
const AUDIO_DEBUG_LOG_LINE_LIMIT = 300;
const TRIGGER_TRACE_LOG_LINE_LIMIT = 300;
const TRIGGER_TRACE_MAX_READS_PER_POLL = 32;
const FEEDBACK_TRACE_LOG_LINE_LIMIT = 300;
const FEEDBACK_TRACE_MAX_READS_PER_POLL = 32;
const FIRMWARE_LOG_MAX_READS_PER_POLL = 64;
const HOST_PERSONA_TRANSITION_TIMEOUT_MS = 8000;
const HOST_PERSONA_TRANSITION_SETTLE_MS = 0;
const HOST_PERSONA_TRANSITION_OPEN_RETRY_MS = 250;
const HOST_PERSONA_RECONNECT_GRACE_MS = 5000;
const HOST_PERSONA_DEFAULT_RENDER_CAPTURE_BUDGET_MS = 200;
const HOST_PERSONA_DEFAULT_RENDER_CACHE_MAX_AGE_MS = 5000;
const HOST_PERSONA_DEFAULT_RENDER_RESTORE_RETRY_MS = 500;
const HOST_PERSONA_DEFAULT_RENDER_RESTORE_GRACE_MS = 4000;
const STANDARD_FEEDBACK_GAIN_PERCENT = 200;
const HAPTICS_STEP = 20;
const SPEAKER_VOLUME_STEP = 10;
const MIC_VOLUME_STEP = 10;
const LIGHTBAR_BRIGHTNESS_STEP = 10;
const TRIGGER_EFFECT_STEP = 10;
const SONY_VENDOR_ID = 0x054c;
const DUALSENSE_PRODUCT_IDS = new Set([0x0ce6, 0x0df2]);
type BridgeDiagnosticsWithoutAudioLog = Omit<
  BridgeDiagnostics,
  | 'audioDebugLogPath'
  | 'firmwareLogDirectory'
  | 'firmwareLogPath'
  | 'firmwareLogEnabled'
  | 'firmwareLogDroppedBytes'
  | 'firmwareLogLastError'
  | 'audioDebugLogLines'
  | 'audioDebugDroppedCount'
  | 'audioDebugStats'
  | 'triggerTraceLines'
  | 'triggerTraceDroppedCount'
  | 'feedbackTraceLines'
  | 'feedbackTraceDroppedCount'
  | 'audioStatus'
>;

type CommandOptions = {
  expectSettingsRevisionChange?: boolean;
  throwOnCommandError?: boolean;
  extraPayload?: ArrayLike<number>;
  allowAckTransportLoss?: boolean;
  allowProtocolMismatch?: boolean;
  expectedTransport?: WinUsbCompanionTransport;
  /**
   * The firmware queues this command and ACKs it from its main loop, so the
   * first ACK read can still hold the previous command's result. Re-read it
   * until the sequence matches or this many milliseconds pass.
   */
  deferredAckTimeoutMs?: number;
};

type FirmwarePlanStep =
  | { type: 'command'; id: keyof typeof COMMAND_ID; value: number; payload?: number[]; ignoreResult?: boolean; skipRevision?: boolean }
  | { type: 'speaker-volume'; value: number }
  | { type: 'lightbar' | 'battery-mode' | 'haptics-gain' | 'classic-rumble-gain' | 'trigger-intensity'
      | 'audio-haptics' | 'audio-engine' | 'speaker' | 'remap' | 'touchpad' | 'turbo' | 'chords' };

type FirmwarePlan = 'apply' | 'power-saving' | 'feedback' | 'speaker' | 'lightbar';
type AckDecision = { state: 'ok'; message: null } | { state: 'stale' | 'rejected' | 'unchanged'; message: string };


type HostPersonaTransitionState = HostPersonaTransition & {
  settlingUntil: number | null;
  reconnectingUntil: number;
  completedAt: number | null;
  /** The transport generation open when the switch began; the switch completes only on a later one. */
  openGeneration: number;
};

type HostPersonaDefaultRenderRestore = {
  to: HostPersonaMode;
  deadlineAt: number;
  nextAttemptAt: number;
  attempts: number;
  inFlight: boolean;
};

export type BridgeToast = {
  title: string;
  body: string;
};

const PRESET_SETTINGS: Record<Exclude<BridgePresetId, 'custom'>, Partial<CompanionSettings>> = {
  balanced: {
    selectedPresetId: 'balanced',
    hapticsEnabled: true,
    hapticsGainPercent: 100,
    feedbackBoostEnabled: false,
    classicRumbleEnabled: true,
    classicRumbleGainPercent: 100,
    speakerEnabled: true,
    speakerVolumePercent: 100,
    adaptiveTriggersEnabled: true,
    triggerEffectIntensityPercent: 100,
    lightbarEnabled: true,
    lightbarColor: '#0000ff',
    lightbarBrightnessPercent: 100,
    lightbarOverrideEnabled: false,
    muteButtonMode: 'normal',
    muteKeyboardBehavior: 'tap'
  },
  quiet: {
    selectedPresetId: 'quiet',
    hapticsEnabled: false,
    classicRumbleEnabled: false,
    speakerEnabled: false,
    adaptiveTriggersEnabled: false,
    lightbarEnabled: true,
    lightbarBrightnessPercent: 35,
    lightbarOverrideEnabled: true,
    muteButtonMode: 'quiet'
  },
  'no-speaker': {
    selectedPresetId: 'no-speaker',
    speakerEnabled: false
  },
  'no-haptics': {
    selectedPresetId: 'no-haptics',
    hapticsEnabled: false,
    classicRumbleEnabled: false
  },
  'no-triggers': {
    selectedPresetId: 'no-triggers',
    adaptiveTriggersEnabled: false,
    triggerEffectIntensityPercent: 0
  },
  'lights-off': {
    selectedPresetId: 'lights-off',
    lightbarEnabled: false,
    lightbarOverrideEnabled: true
  }
};

function isDualSenseDevice(device: HidDeviceSummary): boolean {
  return device.vendorId === SONY_VENDOR_ID
    && DUALSENSE_PRODUCT_IDS.has(device.productId ?? 0)
    && /DualSense/i.test(device.product ?? '');
}

function isBridgeTransportError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error);
  return /WinUSB bridge (?:GET_REPORT|SET_REPORT|sendFeatureReport|getFeatureReport) failed/i.test(message)
    || /WinUSB bridge helper request timed out/i.test(message)
    || /A device attached to the system is not functioning/i.test(message)
    || /No companion bridge is connected/i.test(message);
}

function isProtocolMismatch(error: unknown): error is ProtocolError {
  return error instanceof ProtocolError && error.code === 'bad-version';
}

function emptyDiagnostics(rawDevices: HidDeviceSummary[]): BridgeDiagnostics {
  return {
    hidPath: null,
    protocolVersion: null,
    uptimeSeconds: null,
    settingsRevision: null,
    lastAck: null,
    lastError: null,
    firmwareUpdateAvailable: null,
    lastPollAt: null,
    rawDevices,
    deviceIdentity: null,
    firmwareLogDirectory: null,
    firmwareLogPath: null,
    firmwareLogEnabled: null,
    firmwareLogDroppedBytes: 0,
    firmwareLogLastError: null,
    audioDebugLogPath: null,
    audioDebugLogLines: [],
    audioDebugDroppedCount: 0,
    audioDebugStats: null,
    triggerTraceLines: [],
    triggerTraceDroppedCount: 0,
    feedbackTraceLines: [],
    feedbackTraceDroppedCount: 0,
    audioStatus: null
  };
}

function triggerTestModeValue(mode: TriggerTestMode): number {
  if (mode === 'weapon') return 1;
  if (mode === 'vibration') return 2;
  return 0;
}

function triggerTestTargetValue(target: TriggerTestTarget): number {
  if (target === 'l2') return 1;
  if (target === 'r2') return 2;
  return 0;
}


function normalizeTriggerTestMode(mode: unknown): TriggerTestMode {
  if (mode === 'weapon' || mode === 'vibration') {
    return mode;
  }
  return 'feedback';
}

function normalizeTriggerTestTarget(target: unknown): TriggerTestTarget {
  if (target === 'l2' || target === 'r2') {
    return target;
  }
  return 'both';
}

function normalizePercent(value: unknown): number {
  const numericValue = Number(value);
  return Number.isFinite(numericValue)
    ? Math.max(0, Math.min(100, Math.round(numericValue)))
    : 0;
}

function normalizeAdaptiveTriggerPreviewEffect(
  effect: Partial<AdaptiveTriggerPreviewEffect> | null | undefined
): AdaptiveTriggerPreviewEffect {
  const candidate = effect ?? {};
  return {
    mode: normalizeTriggerTestMode(candidate.mode),
    target: normalizeTriggerTestTarget(candidate.target),
    startPercent: normalizePercent(candidate.startPercent),
    wallPercent: normalizePercent(candidate.wallPercent),
    forcePercent: normalizePercent(candidate.forcePercent)
  };
}

function audioReactiveHapticsSourceKey(source: AudioReactiveHapticsSource): string {
  if (source === 'controller-audio' || source === 'system-audio') {
    return source;
  }
  if (source.processPath) {
    return `app-path:${source.processPath.toLowerCase()}`;
  }
  if (source.executableName) {
    return `app-exe:${source.executableName.toLowerCase()}`;
  }
  return `app-pid:${Math.max(0, Math.round(source.processId))}`;
}

function cloneAudioHapticsSessions(sessions: AudioHapticsSession[]): AudioHapticsSession[] {
  return sessions.map((session) => ({ ...session }));
}

function customSettingUpdate(update: Partial<CompanionSettings>): Partial<CompanionSettings> {
  return { ...update, selectedPresetId: 'custom' };
}

function limitedByte(value: number, suffix = '+'): string {
  return value === 255 ? `${value}${suffix}` : String(value);
}

function hexByte(value: number): string {
  return `0x${value.toString(16).padStart(2, '0')}`;
}

function scaled100Us(value: number): string {
  return value === 255 ? '25500+us' : `${value * 100}us`;
}

function formatMicDebugEvent(prefix: string, args: number[]): string {
  const [type, arg1, arg2, arg3, arg4] = args;
  switch (type) {
    case 0:
      return `${prefix} [HostPico] MIC decode-fail code=${arg1} dropped=${arg2}`;
    case 1:
      return `${prefix} [HostPico] MIC usb-short written=${arg1} target=${arg2} dropped=${arg3}`;
    case 2:
      return `${prefix} [HostPico] MIC packet rx=${arg1} raw_fifo=${arg2}`;
    case 3:
      return `${prefix} [HostPico] MIC playout-underrun usb_fifo=${arg1} decoded_fifo=${arg2} dropped=${arg3}`;
    case 4:
      return `${prefix} [HostPico] MIC raw-fifo-overflow raw_fifo=${arg1} dropped=${arg2}`;
    case 5:
      return `${prefix} [HostPico] MIC raw-fifo-add-fail raw_fifo=${arg1} dropped=${arg2}`;
    case 6:
      return `${prefix} [HostPico] MIC short-packet len=${arg1} dropped=${arg2}`;
    case 7:
      return `${prefix} [HostPico] MIC decoded-fifo-overflow decoded_fifo=${arg1} dropped=${arg2}`;
    case 8:
      return `${prefix} [HostPico] MIC decoded-fifo-add-fail decoded_fifo=${arg1} dropped=${arg2}`;
    case 9:
      return `${prefix} [HostPico] MIC plc-fail code=${arg1} dropped=${arg2}`;
    case 10:
      return `${prefix} [HostPico] MIC plc decoded_fifo=${arg1} samples=${arg2}`;
    default:
      return `${prefix} [HostPico] MIC type=${type} arg1=${arg1} arg2=${arg2} arg3=${arg3} arg4=${arg4}`;
  }
}

type InputShortcutEvent =
  | { kind: 'shortcut'; event: ShortcutEvent }
  | { kind: 'chord-function'; slot: number }
  | { kind: 'touchpad-gesture'; slot: number };

function parseShortcutEvent(event: number): InputShortcutEvent | null {
  if (event >= CHORD_FUNCTION_EVENT_BASE && event < CHORD_FUNCTION_EVENT_BASE + MAX_CHORD_ASSIGNMENTS) {
    return {
      kind: 'chord-function',
      slot: event - CHORD_FUNCTION_EVENT_BASE
    };
  }
  if (event >= SHORTCUT_EVENT.TOUCHPAD_GESTURE_BASE && event < SHORTCUT_EVENT.TOUCHPAD_GESTURE_BASE + 8) {
    return {
      kind: 'touchpad-gesture',
      slot: event - SHORTCUT_EVENT.TOUCHPAD_GESTURE_BASE
    };
  }
  switch (event) {
    case SHORTCUT_EVENT.CONTROLLER_VOLUME_DOWN:
    case SHORTCUT_EVENT.CONTROLLER_VOLUME_UP:
    case SHORTCUT_EVENT.SLEEP_CONTROLLER:
    case SHORTCUT_EVENT.MIC_MUTE_ON:
    case SHORTCUT_EVENT.MIC_MUTE_OFF:
      return { kind: 'shortcut', event };
    default:
      return null;
  }
}

const VIRTUAL_KEY_CODES: Record<string, number> = {
  BACKSPACE: 0x08,
  TAB: 0x09,
  ENTER: 0x0d,
  RETURN: 0x0d,
  SHIFT: 0x10,
  CTRL: 0x11,
  CONTROL: 0x11,
  ALT: 0x12,
  PAUSE: 0x13,
  CAPSLOCK: 0x14,
  ESC: 0x1b,
  ESCAPE: 0x1b,
  SPACE: 0x20,
  PAGEUP: 0x21,
  PAGEDOWN: 0x22,
  END: 0x23,
  HOME: 0x24,
  LEFT: 0x25,
  UP: 0x26,
  RIGHT: 0x27,
  DOWN: 0x28,
  PRINTSCREEN: 0x2c,
  PRTSC: 0x2c,
  PRTSCN: 0x2c,
  SNAPSHOT: 0x2c,
  INSERT: 0x2d,
  DELETE: 0x2e,
  WIN: 0x5b,
  WINDOWS: 0x5b,
  META: 0x5b,
  COMMAND: 0x5b,
  MENU: 0x5d,
  NUMLOCK: 0x90,
  SCROLLLOCK: 0x91,
  PLAYPAUSE: 0xb3,
  MEDIAPLAYPAUSE: 0xb3,
  NEXTTRACK: 0xb0,
  MEDIANEXTTRACK: 0xb0,
  PREVIOUSTRACK: 0xb1,
  MEDIAPREVIOUSTRACK: 0xb1,
  VOLUMEMUTE: 0xad,
  VOLUMEUP: 0xaf,
  VOLUMEDOWN: 0xae
};

for (let index = 0; index < 26; index += 1) {
  VIRTUAL_KEY_CODES[String.fromCharCode(65 + index)] = 0x41 + index;
}
for (let index = 0; index <= 9; index += 1) {
  VIRTUAL_KEY_CODES[String(index)] = 0x30 + index;
  VIRTUAL_KEY_CODES[`NUMPAD${index}`] = 0x60 + index;
}
for (let index = 1; index <= 24; index += 1) {
  VIRTUAL_KEY_CODES[`F${index}`] = 0x6f + index;
}

const MEDIA_ACTION_KEY_CODES: Record<Extract<ChordFunction, { type: 'media' }>['action'], number> = {
  'play-pause': 0xb3,
  'next-track': 0xb0,
  'previous-track': 0xb1,
  mute: 0xad,
  'volume-up': 0xaf,
  'volume-down': 0xae
};

function normalizeVirtualKeyName(key: string): string {
  return key.trim().replace(/\s+/g, '').replace(/-/g, '').toUpperCase();
}

function virtualKeyCodeFor(key: string): number | null {
  const normalized = normalizeVirtualKeyName(key);
  return VIRTUAL_KEY_CODES[normalized] ?? null;
}

const SHIFTED_DIGIT_SYMBOLS: Record<string, string> = {
  '!': '1',
  '@': '2',
  '#': '3',
  $: '4',
  '%': '5',
  '^': '6',
  '&': '7',
  '*': '8',
  '(': '9',
  ')': '0'
};

function formatUsbDebugEvent(prefix: string, args: number[]): string {
  const [type, arg1, arg2, arg3, arg4] = args;
  switch (type) {
    case 1:
      return `${prefix} [USB] AUDIO_SET_INTERFACE itf=${arg1} alt=${arg2} speakerStreaming=${arg3 === 1 ? 'true' : 'false'} micStreaming=${arg4 === 1 ? 'true' : 'false'}`;
    case 2:
      return `${prefix} [USB] AUDIO_GET entity=${hexByte(arg1)} control=${hexByte(arg2)} request=${hexByte(arg3)} len=${arg4}`;
    case 3:
      return `${prefix} [USB] AUDIO_SET entity=${hexByte(arg1)} control=${hexByte(arg2)} request=${hexByte(arg3)} len=${arg4}`;
    case 4:
      return `${prefix} [USB] AUDIO_DISCARD reads=${arg1} maxReads=${arg2} runtime=${arg3} stillAvailable=${arg4 === 1 ? 'true' : 'false'}`;
    case 8:
      return `${prefix} [USB] BULK_PCM_PARTIAL headerWritten=${arg1} payloadWritten=${arg2} payloadBytes=${arg3}`;
    case 9:
      return `${prefix} [USB] BULK_PCM_DROP countLow=${arg1} available=${arg2} packetBytes=${arg3} sequenceLow=${arg4}`;
    case 10:
      return `${prefix} [USB] BULK_PCM_QUEUE_DROP countLow=${arg1} queue=${arg2}/${arg3} sequenceLow=${arg4}`;
    default:
      return `${prefix} [USB] type=${type} arg1=${arg1} arg2=${arg2} arg3=${arg3} arg4=${arg4}`;
  }
}

function normalizeHostPersonaMode(mode: HostPersonaMode): HostPersonaMode {
  if (mode === 'dualsense-edge' || mode === 'xbox' || mode === 'ds4') {
    return mode;
  }
  return 'dualsense';
}

// The USB IDs each persona attaches with (usb_descriptors.c). Without a
// controller the bridge attaches bridge-only (1209:DB08) in every persona.
const HOST_PERSONA_USB_IDS: Record<HostPersonaMode, string> = {
  dualsense: 'vid_054c&pid_0ce6',
  'dualsense-edge': 'vid_054c&pid_0df2',
  ds4: 'vid_054c&pid_09cc',
  xbox: 'vid_1209&pid_db05'
};

/** True when the path is a persona's attachment other than `mode`'s. */
function pathShowsOtherHostPersona(path: string | null, mode: HostPersonaMode): boolean {
  const lowered = path?.toLowerCase() ?? '';
  return Object.entries(HOST_PERSONA_USB_IDS)
    .some(([persona, usbIds]) => persona !== mode && lowered.includes(usbIds));
}

/** "80%", or "80% (charging)" while the controller charges. */
function controllerBatteryText(batteryPercent: number, rawPowerState: number): string {
  return rawPowerState === 0x01 ? `${batteryPercent}% (charging)` : `${batteryPercent}%`;
}

function hostPersonaModeLabel(mode: HostPersonaMode): string {
  if (mode === 'dualsense-edge') return 'DualSense Edge';
  if (mode === 'ds4') return 'DualShock 4';
  return mode === 'xbox' ? 'Xbox Controller' : 'DualSense';
}

function formatHidDebugEvent(prefix: string, args: number[]): string {
  const [type, reportId, reportType, len, firstByte] = args;
  switch (type) {
    case 1:
      return `${prefix} [HID] GET_REPORT report=${hexByte(reportId)} type=${reportType} len=${limitedByte(len)}`;
    case 2:
      return `${prefix} [HID] SET_REPORT report=${hexByte(reportId)} type=${reportType} len=${limitedByte(len)} first=${hexByte(firstByte)}`;
    case 3:
      return `${prefix} [HID] IN_REPORT report=${hexByte(reportId)} len=${limitedByte(len)} buttonByte=${hexByte(firstByte)}`;
    default:
      return `${prefix} [HID] type=${type} report=${hexByte(reportId)} reportType=${reportType} len=${limitedByte(len)} first=${hexByte(firstByte)}`;
  }
}

function formatBtDebugEvent(prefix: string, args: number[]): string {
  const [type, arg1, arg2, arg3, arg4] = args;
  switch (type) {
    case 1:
      return `${prefix} [BT] AUDIO_LATE age=${scaled100Us(arg1)} gap=${scaled100Us(arg2)} nonAudioBefore=${arg3} audioQueueAfter=${arg4}`;
    case 2:
      return `${prefix} [BT] NON_AUDIO_WITH_AUDIO_QUEUED reason=${arg1} queuedAudioAge=${scaled100Us(arg2)} criticalQ=${arg3} statePending=${arg4 === 1 ? 'true' : 'false'}`;
    case 3:
      return `${prefix} [BT] CONTROL_SEND op=${hexByte(arg1)} report=${hexByte(arg2)} age=${scaled100Us(arg3)} controlQ=${arg4}`;
    case 4:
      return `${prefix} [BT] CONTROL_SUPPRESSED op=${hexByte(arg1)} report=${hexByte(arg2)} cached=${arg3 === 1 ? 'true' : 'false'}`;
    default:
      return `${prefix} [BT] type=${type} arg1=${arg1} arg2=${arg2} arg3=${arg3} arg4=${arg4}`;
  }
}

function routeSourceLabel(source: number): string {
  switch (source) {
    case 0:
      return 'persistent';
    case 1:
      return 'headset-change';
    case 2:
      return 'route-primer';
    default:
      return String(source);
  }
}

function formatAudioDebugEvent(event: AudioDebugEventPayload): string {
  const [arg0, arg1, arg2, arg3, arg4] = event.args;
  const prefix = `#${event.sequence} t=${event.timeUs}us`;
  switch (event.eventCode) {
    case AUDIO_DEBUG_EVENT.AUDIO_START:
      return `${prefix} [Audio] START: local audio audio_fifo=${arg0} opus_ready=${arg1} frames=${arg2} packet=${arg3} reportSeq=${arg4}`;
    case AUDIO_DEBUG_EVENT.RESET_GAP:
      return `${prefix} [Audio] RESET: gap detected audio_fifo=${arg0} opus_ready=${arg1} gap_ms=${limitedByte(arg2)} packet=${arg3} skip=${arg4}`;
    case AUDIO_DEBUG_EVENT.CORE1_RESET:
      return `${prefix} [Audio] CORE1: reset encoder opus_fifo_before=${arg0} opus_fifo_after=${arg1} reset_ran=${arg2 === 1 ? 'true' : 'false'} audio_fifo=${arg3}`;
    case AUDIO_DEBUG_EVENT.SKIP_OPUS_PACKET:
      return `${prefix} [Audio] SKIP opus pkt skip_before=${arg0} skip_after=${arg1} opus_fifo=${arg2} packet=${arg3} reportSeq=${arg4}`;
    case AUDIO_DEBUG_EVENT.SEND_SPEAKER_PACKET:
      return `${prefix} [Audio] SEND: speaker opus included audio_fifo=${arg0} opus_ready=${arg1} packet=${arg2} reportSeq=${arg3} headset=${(arg4 & 0x01) !== 0 ? 'true' : 'false'} silence=${(arg4 & 0x02) !== 0 ? 'true' : 'false'}`;
    case AUDIO_DEBUG_EVENT.NO_OPUS_PACKET:
      return `${prefix} [Audio] SUPPRESS: no opus packet audio_fifo=${arg0} opus_ready=${arg1} packet=${arg2} reportSeq=${arg3}`;
    case AUDIO_DEBUG_EVENT.AUDIO_FIFO_DROP:
      return `${prefix} [Audio] DROP: audio_fifo full audio_fifo=${arg0} opus_ready=${arg1} packet=${arg2} reportSeq=${arg3}`;
    case AUDIO_DEBUG_EVENT.AUDIO_FIFO_ADD_FAIL:
      return `${prefix} [Audio] ERROR: audio_fifo add failed audio_fifo=${arg0} opus_ready=${arg1} packet=${arg2} reportSeq=${arg3}`;
    case AUDIO_DEBUG_EVENT.OPUS_FIFO_DROP:
      return `${prefix} [Audio] DROP: opus_fifo full audio_fifo=${arg0} opus_fifo=${arg1}`;
    case AUDIO_DEBUG_EVENT.OPUS_FIFO_ADD_FAIL:
      return `${prefix} [Audio] ERROR: opus_fifo add failed audio_fifo=${arg0} opus_fifo=${arg1}`;
    case AUDIO_DEBUG_EVENT.TEST_HAPTICS_START:
      return `${prefix} [Audio] TEST HAPTICS: start audio_fifo=${arg0} opus_ready=${arg1} haptics_gain=${arg2}%`;
    case AUDIO_DEBUG_EVENT.TEST_HAPTICS_STOP:
      return `${prefix} [Audio] TEST HAPTICS: stop reason=${arg0 === 1 ? 'complete' : 'disconnected'} audio_fifo=${arg1} opus_ready=${arg2}`;
    case AUDIO_DEBUG_EVENT.SPEAKER_ROUTE:
      return `${prefix} [Audio] ROUTE: speaker ${arg0 === 1 ? 'enabled' : 'disabled'} volume=${arg1}% quiet=${arg2 === 1 ? 'true' : 'false'} headset=${arg3 === 1 ? 'true' : 'false'} source=${routeSourceLabel(arg4)}`;
    case AUDIO_DEBUG_EVENT.QUIET_MODE:
      return `${prefix} [Audio] QUIET: ${arg0 === 1 ? 'enabled' : 'disabled'} audio_fifo=${arg1} opus_fifo=${arg2}`;
    case AUDIO_DEBUG_EVENT.SILENCE_PREROLL:
      return `${prefix} [Audio] PREROLL: encoded silence requested=${arg0} queued=${arg1} opus_fifo=${arg2} skip=${arg3}`;
    case AUDIO_DEBUG_EVENT.USB_SILENCE_TAIL:
      return `${prefix} [Audio] TAIL: forwarding USB silence frames=${arg0} audio_fifo=${arg1} opus_ready=${arg2} packet=${arg3} reportSeq=${arg4}`;
    case AUDIO_DEBUG_EVENT.MIC_PACKET:
      return formatMicDebugEvent(prefix, event.args);
    case AUDIO_DEBUG_EVENT.USB_EVENT:
      return formatUsbDebugEvent(prefix, event.args);
    case AUDIO_DEBUG_EVENT.HID_EVENT:
      return formatHidDebugEvent(prefix, event.args);
    case AUDIO_DEBUG_EVENT.BT_EVENT:
      return formatBtDebugEvent(prefix, event.args);
    case AUDIO_DEBUG_EVENT.CPU_LOAD:
      return `${prefix} [CPU] core1Busy=${arg0}% core1Speaker=${arg1}% core1Mic=${arg2}% audioLoopMax=${scaled100Us(arg3)} audioLoopGapMax=${scaled100Us(arg4)}`;
    default:
      return `${prefix} [Audio] UNKNOWN code=${event.eventCode} args=${event.args.join(',')}`;
  }
}

function formatAudioStats(stats: AudioDebugStatsPayload): string {
  return [
    '[AudioStats]',
    `version=${stats.statsVersion}`,
    `usbAudioGapMaxUs=${stats.usbAudioGapMaxUs}`,
    `usbAudioGapOver1500Count=${stats.usbAudioGapOver1500Count}`,
    `opusEncodeMaxUs=${stats.opusEncodeMaxUs}`,
    `opusEncodeOverBudgetCount=${stats.opusEncodeOverBudgetCount}`,
    `audio0x36EnqueueToSendMaxUs=${stats.audio0x36EnqueueToSendMaxUs}`,
    `audio0x36SendGapMaxUs=${stats.audio0x36SendGapMaxUs}`,
    `audio0x36LateCountOver12000Us=${stats.audio0x36LateCountOver12000Us}`,
    `audio0x36DropOldestCount=${stats.audio0x36DropOldestCount}`,
    `audioGenerationDropCount=${stats.audioGenerationDropCount}`,
    `nonAudioReportsBetweenAudioMax=${stats.nonAudioReportsBetweenAudioMax}`,
    `btAudioQueueDepthMax=${stats.btAudioQueueDepthMax}`,
    `audio0x36EnqueuedCount=${stats.audio0x36EnqueuedCount}`,
    `audio0x36SentCount=${stats.audio0x36SentCount}`,
    `criticalStarvingAudioCount=${stats.criticalStarvingAudioCount}`
  ].join(' ');
}

function triggerTraceStageLabel(stage: number): string {
  switch (stage) {
    case 1:
      return 'HOST';
    case 2:
      return 'BRIDGE-IN';
    case 3:
      return 'BRIDGE-OUT';
    case 4:
      return 'BT';
    case 5:
      return 'DROP';
    default:
      return `stage-${stage}`;
  }
}

function outputDecisionLabel(decision: number): string {
  switch (decision) {
    case 0:
      return 'raw';
    case 1:
      return 'critical-direct';
    case 2:
      return 'audio';
    case 3:
      return 'state-only';
    case 4:
      return 'critical-flags';
    case 5:
      return 'critical-payload';
    case 6:
      return 'noop';
    default:
      return String(decision);
  }
}

function hexBytes(values: number[]): string {
  return values.map(hexByte).join(' ');
}

function formatTriggerTraceEvent(event: TriggerTraceEventPayload): string {
  return [
    `#${event.sequence}`,
    `t=${event.timeMs}ms`,
    triggerTraceStageLabel(event.stage),
    `report=${hexByte(event.reportId)}`,
    `len=${limitedByte(event.length)}`,
    `seq=${hexByte(event.sequenceTag)}`,
    `flags=${hexByte(event.flag0)}/${hexByte(event.flag1)}/${hexByte(event.flag2)}`,
    `power=${hexByte(event.motorPower)}`,
    `decision=${outputDecisionLabel(event.decision)}`,
    `R=[${hexBytes(event.rightTrigger)}]`,
    `L=[${hexBytes(event.leftTrigger)}]`
  ].join(' ');
}

function feedbackTraceStageLabel(stage: number): string {
  switch (stage) {
    case 1:
      return 'HOST';
    case 2:
      return 'BRIDGE-IN';
    case 3:
      return 'BRIDGE-OUT';
    case 4:
      return 'BT';
    case 5:
      return 'DROP';
    case 6:
      return 'RESERVED-6';
    case 7:
      return 'RESERVED-7';
    case 8:
      return 'AUDIO-ENQUEUE';
    case 9:
      return 'AUDIO-DROP';
    case 10:
      return 'LOCAL-AUDIO';
    default:
      return `stage-${stage}`;
  }
}

function outputTraceRouteLabels(flags: number): string {
  const labels: string[] = [];
  if ((flags & 0x01) !== 0) {
    labels.push('state-pending');
  }
  if ((flags & 0x02) !== 0) {
    labels.push('protected');
  }
  if ((flags & 0x04) !== 0) {
    labels.push('audio-recent');
  }
  if ((flags & 0x08) !== 0) {
    labels.push('route-primed');
  }
  if ((flags & 0x10) !== 0) {
    labels.push('usb-speaker');
  }
  if ((flags & 0x20) !== 0) {
    labels.push('classic-active');
  }
  if ((flags & 0x40) !== 0) {
    labels.push('send-audio');
  }
  if ((flags & 0x80) !== 0) {
    labels.push('send-output');
  }
  return labels.length === 0 ? '-' : labels.join(',');
}

function outputTraceTransformLabels(flags: number): string {
  const labels: string[] = [];
  if ((flags & 0x01) !== 0) {
    labels.push('strip-zero-rumble');
  }
  if ((flags & 0x02) !== 0) {
    labels.push('split-state');
  }
  if ((flags & 0x04) !== 0) {
    labels.push('protected');
  }
  if ((flags & 0x08) !== 0) {
    labels.push('classic-rumble');
  }
  if ((flags & 0x10) !== 0) {
    labels.push('feedback-state');
  }
  if ((flags & 0x20) !== 0) {
    labels.push('state');
  }
  return labels.length === 0 ? '-' : labels.join(',');
}

function feedbackTraceDetailFields(event: FeedbackTraceEventPayload): string[] {
  const fields = [`detail=${event.detail0}/${event.detail1}/${event.detail2}/${event.detail3}`];
  if (![2, 3, 4, 5, 8, 9].includes(event.stage)) {
    return fields;
  }

  fields.push(`q=C${event.detail0}/A${event.detail1}`);
  fields.push(`route=${outputTraceRouteLabels(event.detail2)}`);
  if (event.stage === 3 || event.stage === 5) {
    fields.push(`xf=${outputTraceTransformLabels(event.detail3)}`);
  } else if (event.stage === 4 || event.stage === 9) {
    fields.push(`age=${event.detail3}ms`);
  }
  return fields;
}

function formatFeedbackTraceEvent(event: FeedbackTraceEventPayload): string {
  return [
    `#${event.sequence}`,
    `t=${event.timeMs}ms`,
    feedbackTraceStageLabel(event.stage),
    `report=${hexByte(event.reportId)}`,
    `len=${limitedByte(event.length)}`,
    `seq=${hexByte(event.sequenceTag)}`,
    `flags=${hexByte(event.flag0)}/${hexByte(event.flag1)}/${hexByte(event.flag2)}`,
    `motors=R${hexByte(event.motorRight)} L${hexByte(event.motorLeft)}`,
    `haptic=peak${event.hapticPeak} mean${event.hapticMean} nz${event.hapticNonZero}`,
    `decision=${outputDecisionLabel(event.decision)}`,
    ...feedbackTraceDetailFields(event)
  ].join(' ');
}

function delay(milliseconds: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, milliseconds);
  });
}

export class BridgeService extends EventEmitter {
  private device: WinUsbCompanionTransport | null = null;
  private readonly bridgeCensusSource: BridgeCensusPort = new BridgeCensusClient();
  private bridgeCensus: BridgeCensus | null = null;
  private lastBridgeCensusAt = 0;
  /** Set when the transport opens; the first status read then checks the census lists its path. */
  private openedDeviceCensusCheckPending = false;
  /** A bridge opened to find out whether it is the selected one. */
  private bridgeIdentityProbe: { path: string; expectedUniqueId: string } | null = null;
  /** Paths a probe could not match to the selected bridge, until the census, the selection or a refresh changes. */
  private readonly probedBridgePaths = new Set<string>();
  /** The census's paths, to forget probe results when a bridge attaches or leaves. */
  private bridgeCensusPathKey = '';
  /** When a census last listed the selected bridge (0: not this run); it is away only briefly while it reattaches. */
  private selectedBridgeSeenAt = 0;
  /** Counts transport opens, so a persona switch knows the bridge came back after it. */
  private deviceOpenGeneration = 0;
  private connectedBridgeUniqueId: string | null = null;
  private connectedControllerMac: string | null = null;
  private bindingAppliedForMac: string | null = null;
  private devicePath: string | null = null;
  private readonly polling = createBridgePolling();
  private stopping = false;
  private reapplyWork: Promise<void> | null = null;
  private stickInputPreview: StickInputPreviewPayload | null = null;
  private readonly systemAudioHapticsEngine = new SystemAudioHapticsEngine();
  private readonly audioHapticsSessionMonitor = new AudioHapticsSessionMonitor();
  private readonly micKeepaliveEngine = new MicKeepaliveEngine();
  private readonly hidDiscovery = new HidDiscoveryClient();
  private readonly gameProfileMonitor = new GameProfileMonitor();
  private currentActiveGame: ActiveGameInfo | null = null;
  private autoSwitchedBaseProfileId: string | null = null;
  private autoSwitchedBaseRemapProfileId: string | null = null;
  private unavailableDiscoveryRequested = false;
  private unavailableDevices: HidDeviceSummary[] = [];
  private audioHapticsSessionCache: { key: string; expiresAt: number; sessions: AudioHapticsSession[] } | null = null;
  private audioHapticsSessionListInFlight: Promise<AudioHapticsSession[]> | null = null;
  private audioHapticsSessionListInFlightKey: string | null = null;
  private snapshot: BridgeSnapshot;
  private lastEmittedSnapshotSignature: string | null = null;
  private readonly audioDebugLogPath: string | null = null;
  private firmwareLogPath: string | null = null;
  private firmwareLogEnabled: boolean | null = null;
  private firmwareLogDroppedBytes = 0;
  private firmwareLogLastError: string | null = null;
  private audioDebugLogLines: string[] = [];
  private audioDebugDroppedCount = 0;
  private audioDebugStats: AudioDebugStatsPayload | null = null;
  private triggerTraceLines: string[] = [];
  private triggerTraceDroppedCount = 0;
  private triggerTraceSupported: boolean | null = null;
  private feedbackTraceLines: string[] = [];
  private feedbackTraceDroppedCount = 0;
  private feedbackTraceSupported: boolean | null = null;
  private audioStatus: AudioStatusPayload | null = null;
  private incompatibleCompanionProtocolVersion: ReportProtocolVersion | null = null;
  private lastAudioStatsSignature: string | null = null;
  private systemAudioHapticsRetryAt = 0;
  private systemAudioHapticsFailures = 0;
  private systemAudioHapticsRunningSince: number | null = null;
  private systemAudioHapticsWaitingForApp = false;
  private systemAudioHapticsExitedAppProcessId: number | null = null;
  private bootloaderConfirmation: BootloaderConfirmationPresentation | null = null;
  private bootloaderConfirmationCancelled = false;
  private hapticsTestInFlight: Promise<BridgeSnapshot> | null = null;
  private hapticsTestActive = false;
  private systemAudioHapticsPassthroughActive = false;
  private lastAudioStatusReadAt = 0;
  private lastAudioDebugReadAt = 0;
  private lastTriggerTraceReadAt = 0;
  private lastFeedbackTraceReadAt = 0;
  private hostPersonaTransition: HostPersonaTransitionState | null = null;
  private completedHostPersonaMode: HostPersonaMode | null = null;
  private hostPersonaDefaultRenderRestore: HostPersonaDefaultRenderRestore | null = null;
  private lastDefaultRenderEndpointStatus: DefaultRenderEndpointStatus | null = null;
  private lastDefaultRenderEndpointStatusAt = 0;
  private controllerPowerSavingActive: boolean | null = null;
  private previousControllerConnected: boolean | null = null;
  /** Set while the connect toast waits for the first battery level. */
  private connectToastDeadline: number | null = null;
  private lowBatteryToastActive = false;
  private resetEvidence: ResetEvidencePayload | null = null;
  private shortcutActionQueue: Promise<void> = Promise.resolve();
  private readonly shortcutActionHandlers: Partial<Record<ShortcutEvent, () => Promise<void>>> = {
    [SHORTCUT_EVENT.CONTROLLER_VOLUME_DOWN]: () => this.applyControllerVolumeShortcut(-10),
    [SHORTCUT_EVENT.CONTROLLER_VOLUME_UP]: () => this.applyControllerVolumeShortcut(10),
    [SHORTCUT_EVENT.SLEEP_CONTROLLER]: () => this.applySleepShortcut(),
    [SHORTCUT_EVENT.MIC_MUTE_ON]: () => this.applyControllerMicMuteEvent(true),
    [SHORTCUT_EVENT.MIC_MUTE_OFF]: () => this.applyControllerMicMuteEvent(false),
  };

  private readonly wakeOnLan: WakeOnLanService;
  private readonly wakeOnLanReadiness = new WakeOnLanReadinessService();
  private readonly keyboardInput: KeyboardInputPort = new KeyboardInputHelper();

  constructor(
    private readonly settingsStore: SettingsStore,
    private readonly bootloaderAuthorizationStore?: BootloaderAuthorizationStorePort,
    wakeOnLanTargets: WakeOnLanTargetsPort = new WindowsWakeOnLanTargets()
  ) {
    super();
    this.wakeOnLan = new WakeOnLanService({
      session: () => this.wakeOnLanSession(),
      read: (bridgeId) => this.readWakeOnLanStatus(bridgeId),
      send: (operation, payload, bridgeId) => this.sendWakeOnLanCommand(operation, payload, bridgeId),
      targets: wakeOnLanTargets,
      now: () => Date.now(),
      delay: (milliseconds) => new Promise<void>((resolve) => {
        setTimeout(resolve, milliseconds);
      })
    });
    this.snapshot = {
      state: 'no-bridge',
      message: 'No bridge detected',
      status: null,
      settings: this.settingsStore.get(),
      diagnostics: this.withAudioDebugDiagnostics(emptyDiagnostics([])),
      personaTransition: null,
      bridgeDevices: null
    };
    this.syncAudioHelperBridgeTarget();
    this.systemAudioHapticsEngine.on('error', (error: Error) => {
      this.appendAudioDebugLines([`[SystemHaptics] error: ${error.message}`]);
      this.emitSnapshot();
    });
    this.systemAudioHapticsEngine.on('status', (line: string) => {
      if (line) {
        this.appendAudioDebugLines([`[SystemHaptics] ${line}`]);
      }
      void this.handleSystemAudioHapticsStatus(line);
      this.emitSnapshot();
    });
    this.audioHapticsSessionMonitor.on('error', (error: Error) => {
      this.appendAudioDebugLines([`[AudioSessions] error: ${error.message}`]);
      this.emitSnapshot();
    });
    this.audioHapticsSessionMonitor.on('status', (line: string) => {
      if (line) {
        this.appendAudioDebugLines([`[AudioSessions] ${line}`]);
      }
      this.emitSnapshot();
    });
    this.audioHapticsSessionMonitor.on('sessions', () => {
      this.audioHapticsSessionCache = null;
    });
    this.micKeepaliveEngine.on('error', (error: Error) => {
      this.appendAudioDebugLines([`[MicKeepalive] error: ${error.message}`]);
      this.emitSnapshot();
    });
    this.micKeepaliveEngine.on('status', (line: string) => {
      if (line) {
        this.appendAudioDebugLines([`[MicKeepalive] ${line}`]);
      }
      this.emitSnapshot();
    });
    this.gameProfileMonitor.on('foreground-change', (event: ForegroundProcessEvent) => {
      this.handleForegroundChange(event);
    });
    this.gameProfileMonitor.start();
  }

  private enqueueShortcutEvent(event: InputShortcutEvent): void {
    this.shortcutActionQueue = this.enqueueBridgeEffect('shortcut', () => this.dispatchInputShortcutAction(event))
      .catch(() => { /* A failed action must leave later shortcut events active. */ });
  }

  private async pollShortcutEvent(): Promise<void> {
    const now = Date.now();
    if (this.polling.expirePreview(now)) {
      if (this.stickInputPreview !== null) {
        this.stickInputPreview = null;
        this.emitSnapshot();
      }
    }

    const device = this.device;
    if (!device || !this.polling.shortcutReadDue(now)) {
      return;
    }
    try {
      const input = parseCompanionInputReport(
        await device.getFeatureReport(REPORT_ID.INPUT, REPORT_LENGTH)
      );
      this.polling.shortcutReadCompleted();
      const event = parseShortcutEvent(input.shortcutEvent);
      if (event !== null) {
        this.enqueueShortcutEvent(event);
      }
      if (this.polling.previewActive(now)) {
        const nextPreview = input.stickPreview;
        if (
          nextPreview?.sequence !== this.stickInputPreview?.sequence
          || nextPreview?.raw.lx !== this.stickInputPreview?.raw.lx
          || nextPreview?.raw.ly !== this.stickInputPreview?.raw.ly
          || nextPreview?.raw.rx !== this.stickInputPreview?.raw.rx
          || nextPreview?.raw.ry !== this.stickInputPreview?.raw.ry
        ) {
          this.stickInputPreview = nextPreview;
          this.emitSnapshot();
        }
      }
    } catch {
      // Shortcut polling is optional and should never make the bridge look
      // disconnected on its own. Keep retrying so one transient control
      // transfer failure does not leave controller shortcuts on the slow
      // status-poll path.
      this.polling.shortcutReadCompleted(Date.now());
    }
  }

  private async readResetEvidence(): Promise<ResetEvidencePayload | null> {
    if (!this.device) {
      return null;
    }
    try {
      return parseResetEvidenceReport(
        await this.device.getFeatureReport(REPORT_ID.RESET_EVIDENCE, REPORT_LENGTH)
      );
    } catch {
      // Supplementary, and absent from firmware before 2.0.
      return null;
    }
  }

  private async readDeviceIdentity(): Promise<CompanionDeviceIdentityPayload | null> {
    if (!this.device) {
      return null;
    }
    try {
      return parseDeviceIdentityReport(
        await this.device.getFeatureReport(REPORT_ID.DEVICE_IDENTITY, REPORT_LENGTH)
      );
    } catch {
      // Identity is supplementary. A transient feature-read failure must not
      // make an otherwise healthy bridge appear disconnected.
      return null;
    }
  }

  start(): void {
    this.stopping = false;
    this.polling.start(workflowCallback((operation, input) => {
      switch (operation) {
        case 'status': return this.poll();
        case 'shortcut': return this.runShortcutPoll();
        case 'error': return this.publishError(new Error(String(input)));
        default: throw new Error(`Unknown polling callback: ${operation}`);
      }
    }, () => true));
  }

  async stop(): Promise<void> {
    this.stopping = true;
    this.polling.stop();
    this.polling.resetSession(true);

    // A running Wake-on-LAN change stops at its next step; the firmware owns
    // the radio teardown and drops unsaved staging on its own deadline.
    this.wakeOnLan.stop();
    this.keyboardInput.stop();
    this.bridgeCensusSource.stop();
    await this.stopControllerAudioPolling();
    this.gameProfileMonitor.stop();
    this.hidDiscovery.stop();
    this.closeDevice();
    await this.reapplyWork;
  }

  getSnapshot(): BridgeSnapshot {
    return structuredClone({
      ...this.snapshot,
      activeGame: this.currentActiveGame,
      stickInputPreview: this.polling.previewActive(Date.now())
        ? this.stickInputPreview
        : null,
      bootloaderConfirmation: this.bootloaderConfirmation
    });
  }

  requestStickInputPreview(): BridgeSnapshot {
    this.polling.renewPreview(Date.now());
    return this.getSnapshot();
  }

  releaseStickInputPreview(): BridgeSnapshot {
    const hadPreview = this.stickInputPreview !== null;
    this.polling.releasePreview();
    this.stickInputPreview = null;
    if (hadPreview) {
      this.emitSnapshot();
    }
    return this.getSnapshot();
  }

  listDevices(): Promise<HidDeviceSummary[]> {
    return this.hidDiscovery.listDevices();
  }

  async setFirmwareLogDirectory(directory: string | null): Promise<BridgeSnapshot> {
    const normalizedDirectory = typeof directory === 'string' && directory.trim()
      ? path.resolve(directory.trim())
      : null;
    const settings = this.settingsStore.update({ firmwareLogDirectory: normalizedDirectory });
    this.firmwareLogPath = null;
    this.firmwareLogEnabled = null;
    this.firmwareLogDroppedBytes = 0;
    this.firmwareLogLastError = null;
    if (normalizedDirectory && this.device) {
      await this.readFirmwareLog();
    }
    this.snapshot = {
      ...this.snapshot,
      settings,
      diagnostics: this.withAudioDebugDiagnostics(this.snapshot.diagnostics)
    };
    this.emitSnapshot();
    return this.getSnapshot();
  }

  private controllerAudioReady(status = this.snapshot.status): boolean {
    return Boolean(status?.controllerConnected);
  }

  private currentHostPersonaMode(): HostPersonaMode {
    return normalizeHostPersonaMode(
      this.snapshot.status?.hostPersonaMode ?? this.settingsStore.get().hostPersonaMode
    );
  }

  private async stopAudioHapticsSessionPolling(): Promise<void> {
    this.audioHapticsSessionCache = null;
    this.audioHapticsSessionListInFlight = null;
    this.audioHapticsSessionListInFlightKey = null;
    await this.audioHapticsSessionMonitor.stop();
  }

  private async stopControllerAudioPolling(): Promise<void> {
    this.resetSystemAudioHapticsRecovery();
    this.systemAudioHapticsPassthroughActive = false;
    await this.systemAudioHapticsEngine.stop();
    await this.stopAudioHapticsSessionPolling();
    await this.micKeepaliveEngine.stop();
  }

  async listAudioHapticsSessions(): Promise<AudioHapticsSession[]> {
    if (!this.controllerAudioReady()) {
      await this.stopAudioHapticsSessionPolling();
      return [];
    }

    const source = this.settingsStore.get().audioReactiveHapticsSource;
    const key = audioReactiveHapticsSourceKey(source);
    const now = Date.now();
    if (this.audioHapticsSessionCache?.key === key && now < this.audioHapticsSessionCache.expiresAt) {
      return cloneAudioHapticsSessions(this.audioHapticsSessionCache.sessions);
    }
    if (this.audioHapticsSessionListInFlight && this.audioHapticsSessionListInFlightKey === key) {
      return cloneAudioHapticsSessions(await this.audioHapticsSessionListInFlight);
    }

    this.audioHapticsSessionListInFlightKey = key;
    this.audioHapticsSessionListInFlight = this.audioHapticsSessionMonitor.listSessions()
      .then((sessions) => {
        if (this.controllerAudioReady()) {
          this.audioHapticsSessionCache = {
            key,
            expiresAt: Date.now() + AUDIO_HAPTICS_SESSION_CACHE_MS,
            sessions: cloneAudioHapticsSessions(sessions)
          };
        }
        return sessions;
      })
      .catch((error) => {
        const message = error instanceof Error ? error.message : String(error);
        this.appendAudioDebugLines([`[AudioSessions] monitor unavailable error=${message}`]);
        return [];
      })
      .finally(() => {
        this.audioHapticsSessionListInFlight = null;
        this.audioHapticsSessionListInFlightKey = null;
      });

    const sessions = await this.audioHapticsSessionListInFlight;
    if (!this.controllerAudioReady()) {
      await this.stopAudioHapticsSessionPolling();
      return [];
    }
    return cloneAudioHapticsSessions(sessions);
  }

  async repairWindowsDeviceCache(): Promise<WindowsDeviceCleanupResult> {
    return repairWindowsDevices(
      Boolean(this.snapshot.status?.controllerConnected),
      process.resourcesPath,
      path.resolve(__dirname, '..', '..', '..')
    );
  }

  pausePollingFor(milliseconds: number): void {
    this.polling.pauseUntil(Date.now() + milliseconds);
  }

  private async runShortcutPoll(): Promise<void> {
    if (this.polling.shortcutsAllowed()) {
      await this.pollShortcutEvent();
    }
  }

  private scheduleHostPersonaTransitionPoll(): void {
    if (this.isHostPersonaTransitionActive()) {
      this.polling.scheduleRediscovery();
    }
  }

  private clearHostPersonaTransitionPollTimer(): void {
    this.polling.clearRediscovery();
  }

  private withAudioDebugDiagnostics(diagnostics: BridgeDiagnosticsWithoutAudioLog): BridgeDiagnostics {
    return {
      ...diagnostics,
      firmwareLogDirectory: this.settingsStore.get().firmwareLogDirectory,
      firmwareLogPath: this.firmwareLogPath,
      firmwareLogEnabled: this.firmwareLogEnabled,
      firmwareLogDroppedBytes: this.firmwareLogDroppedBytes,
      firmwareLogLastError: this.firmwareLogLastError,
      audioDebugLogPath: this.audioDebugLogPath,
      audioDebugLogLines: [...this.audioDebugLogLines],
      audioDebugDroppedCount: this.audioDebugDroppedCount,
      audioDebugStats: this.audioDebugStats ? { ...this.audioDebugStats } : null,
      triggerTraceLines: [...this.triggerTraceLines],
      triggerTraceDroppedCount: this.triggerTraceDroppedCount,
      feedbackTraceLines: [...this.feedbackTraceLines],
      feedbackTraceDroppedCount: this.feedbackTraceDroppedCount,
      audioStatus: this.audioStatus ? { ...this.audioStatus } : null
    };
  }

  private expireHostPersonaTransition(now = Date.now()): HostPersonaTransitionState | null {
    const transition = this.hostPersonaTransition;
    if (!transition) {
      return null;
    }
    if (now >= transition.reconnectingUntil) {
      this.hostPersonaTransition = null;
      this.clearHostPersonaTransitionPollTimer();
      return null;
    }
    return transition;
  }

  private hostPersonaTransitionSnapshot(now = Date.now()): HostPersonaTransition | null {
    const transition = this.expireHostPersonaTransition(now);
    if (!transition || transition.completedAt !== null) {
      return null;
    }
    if (transition.settlingUntil !== null && now >= transition.settlingUntil) {
      return null;
    }
    return this.hostPersonaTransitionPublicSnapshot(transition);
  }

  private hostPersonaTransitionMaskSnapshot(now = Date.now()): HostPersonaTransition | null {
    const transition = this.expireHostPersonaTransition(now);
    if (!transition) {
      return null;
    }
    return this.hostPersonaTransitionPublicSnapshot(transition);
  }

  private hostPersonaTransitionPublicSnapshot(transition: HostPersonaTransitionState): HostPersonaTransition {
    return {
      from: transition.from,
      to: transition.to,
      startedAt: transition.startedAt,
      deadlineAt: transition.deadlineAt
    };
  }

  private isHostPersonaTransitionActive(now = Date.now()): boolean {
    return this.expireHostPersonaTransition(now) !== null;
  }

  private hostPersonaTransitionMessage(transition: HostPersonaTransition, forceReconnecting = false): string {
    const activeTransition = this.hostPersonaTransition;
    if (
      forceReconnecting
      || (
        activeTransition
        && activeTransition.to === transition.to
        && activeTransition.settlingUntil === null
        && Date.now() >= activeTransition.deadlineAt
      )
    ) {
      return `Please wait, reconnecting to ${hostPersonaModeLabel(transition.to)} mode`;
    }
    return `Switching to ${hostPersonaModeLabel(transition.to)} mode`;
  }

  private beginHostPersonaTransition(to: HostPersonaMode, from: HostPersonaMode): void {
    const now = Date.now();
    this.hostPersonaTransition = {
      from,
      to,
      startedAt: now,
      deadlineAt: now + HOST_PERSONA_TRANSITION_TIMEOUT_MS,
      settlingUntil: null,
      reconnectingUntil: now + HOST_PERSONA_TRANSITION_TIMEOUT_MS + HOST_PERSONA_RECONNECT_GRACE_MS,
      completedAt: null,
      openGeneration: this.deviceOpenGeneration
    };
  }

  private async getDefaultRenderEndpointStatus(): Promise<DefaultRenderEndpointStatus> {
    return getDefaultRenderEndpointStatus();
  }

  private async setDefaultRenderBridgeEndpoint(mode: HostPersonaMode): Promise<void> {
    await setDefaultRenderBridgeEndpoint(mode);
  }

  private async defaultRenderIsBridgeEndpoint(): Promise<boolean> {
    const refresh = this.getDefaultRenderEndpointStatus()
      .then((status) => {
        this.lastDefaultRenderEndpointStatus = status;
        this.lastDefaultRenderEndpointStatusAt = Date.now();
        return status;
      })
      .catch((error) => {
        const message = error instanceof Error ? error.message : String(error);
        this.appendAudioDebugLines([`[HostBridge] default render check skipped: ${message}`]);
        return null;
      });
    const cached = Date.now() - this.lastDefaultRenderEndpointStatusAt
      <= HOST_PERSONA_DEFAULT_RENDER_CACHE_MAX_AGE_MS
      ? this.lastDefaultRenderEndpointStatus
      : null;

    if (cached) {
      // Give an already-resolved query one microtask to replace the sample.
      // A real helper query stays in the background and cannot delay the command.
      await Promise.resolve();
      const status = this.lastDefaultRenderEndpointStatus ?? cached;
      this.appendAudioDebugLines([
        `[HostBridge] default render before persona switch device='${status.deviceName}' bridge=${status.isBridgeEndpoint} source=cache`
      ]);
      return status.isBridgeEndpoint;
    }

    let timeout: ReturnType<typeof setTimeout> | null = null;
    const result = await Promise.race([
      refresh,
      new Promise<'timeout'>((resolve) => {
        timeout = setTimeout(() => resolve('timeout'), HOST_PERSONA_DEFAULT_RENDER_CAPTURE_BUDGET_MS);
      })
    ]);
    if (timeout) {
      clearTimeout(timeout);
    }
    if (result === 'timeout') {
      this.appendAudioDebugLines([
        `[HostBridge] default render check deferred beyond ${HOST_PERSONA_DEFAULT_RENDER_CAPTURE_BUDGET_MS}ms; persona switch continuing`
      ]);
      return false;
    }
    if (!result) {
      return false;
    }
    this.appendAudioDebugLines([
      `[HostBridge] default render before persona switch device='${result.deviceName}' bridge=${result.isBridgeEndpoint} source=live`
    ]);
    return result.isBridgeEndpoint;
  }

  private queueHostPersonaDefaultRenderRestore(to: HostPersonaMode): void {
    const now = Date.now();
    this.hostPersonaDefaultRenderRestore = {
      to,
      deadlineAt: now
        + HOST_PERSONA_TRANSITION_TIMEOUT_MS
        + HOST_PERSONA_RECONNECT_GRACE_MS
        + HOST_PERSONA_DEFAULT_RENDER_RESTORE_GRACE_MS,
      nextAttemptAt: 0,
      attempts: 0,
      inFlight: false
    };
  }

  private async restoreHostPersonaDefaultRenderIfReady(status: BridgeStatusPayload): Promise<void> {
    const restore = this.hostPersonaDefaultRenderRestore;
    if (!restore || restore.inFlight || status.hostPersonaMode !== restore.to) {
      return;
    }

    const now = Date.now();
    if (now < restore.nextAttemptAt) {
      return;
    }
    const transition = this.hostPersonaTransition;
    if (transition && transition.to === restore.to && transition.completedAt === null) {
      return;
    }
    if (now >= restore.deadlineAt) {
      this.hostPersonaDefaultRenderRestore = null;
      this.appendAudioDebugLines([
        `[HostBridge] default render restore expired persona=${restore.to} attempts=${restore.attempts}`
      ]);
      return;
    }

    restore.inFlight = true;
    restore.attempts += 1;
    try {
      await this.setDefaultRenderBridgeEndpoint(restore.to);
      this.hostPersonaDefaultRenderRestore = null;
      this.appendAudioDebugLines([
        `[HostBridge] default render restored for persona=${restore.to}`
      ]);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      restore.nextAttemptAt = Date.now() + HOST_PERSONA_DEFAULT_RENDER_RESTORE_RETRY_MS;
      if (restore.attempts <= 3) {
        this.appendAudioDebugLines([
          `[HostBridge] default render restore retry persona=${restore.to} attempts=${restore.attempts} error=${message}`
        ]);
      }
    } finally {
      if (this.hostPersonaDefaultRenderRestore === restore) {
        restore.inFlight = false;
      }
    }
  }

  private advanceHostPersonaTransition(status: BridgeStatusPayload, now = Date.now()): HostPersonaTransition | null {
    const transition = this.expireHostPersonaTransition(now);
    if (!transition) {
      return null;
    }
    const result = invokeBridgeCore<Pick<HostPersonaTransitionState, 'settlingUntil' | 'completedAt' | 'reconnectingUntil'> | null>(
      'connection.persona', {
        transition,
        mode: status.hostPersonaMode,
        generation: this.deviceOpenGeneration,
        wrongPath: pathShowsOtherHostPersona(this.devicePath, transition.to),
        now,
        settleMs: HOST_PERSONA_TRANSITION_SETTLE_MS,
        reconnectMs: HOST_PERSONA_RECONNECT_GRACE_MS
      }
    );
    if (result) {
      const newlyCompleted = transition.completedAt === null && result.completedAt !== null;
      Object.assign(transition, result);
      if (newlyCompleted) {
        this.completedHostPersonaMode = transition.to;
        this.clearHostPersonaTransitionPollTimer();
      }
      if (transition.completedAt !== null) {
        return null;
      }
    }
    return this.hostPersonaTransitionSnapshot(now);
  }

  private transitionDiagnostics(rawDevices: HidDeviceSummary[]): BridgeDiagnostics {
    return this.withAudioDebugDiagnostics({
      ...this.snapshot.diagnostics,
      lastError: null,
      lastPollAt: Date.now(),
      rawDevices
    });
  }

  private applyHostPersonaTransitionSnapshot(rawDevices: HidDeviceSummary[]): boolean {
    const now = Date.now();
    const transition = this.hostPersonaTransitionMaskSnapshot(now);
    if (!transition) {
      return false;
    }
    const activeTransition = this.hostPersonaTransition;
    const forceReconnecting = Boolean(activeTransition?.completedAt !== null);
    this.snapshot = {
      ...this.snapshot,
      state: 'transitioning',
      message: this.hostPersonaTransitionMessage(transition, forceReconnecting),
      settings: this.settingsStore.get(),
      diagnostics: this.transitionDiagnostics(rawDevices),
      personaTransition: transition
    };
    this.scheduleHostPersonaTransitionPoll();
    return true;
  }

  private appendAudioDebugLines(lines: string[]): void {
    if (!AUDIO_DEBUG_DIAGNOSTICS_ENABLED) {
      return;
    }
    if (lines.length === 0) {
      return;
    }

    this.audioDebugLogLines.push(...lines);
    if (this.audioDebugLogLines.length > AUDIO_DEBUG_LOG_LINE_LIMIT) {
      this.audioDebugLogLines = this.audioDebugLogLines.slice(-AUDIO_DEBUG_LOG_LINE_LIMIT);
    }
    this.snapshot = {
      ...this.snapshot,
      diagnostics: this.withAudioDebugDiagnostics(this.snapshot.diagnostics)
    };
  }

  private consumeCompletedHostPersonaMode(): HostPersonaMode | null {
    const mode = this.completedHostPersonaMode;
    this.completedHostPersonaMode = null;
    return mode;
  }

  private async restartSystemAudioHapticsAfterPersonaTransition(mode: HostPersonaMode): Promise<void> {
    this.resetSystemAudioHapticsRecovery();
    await this.systemAudioHapticsEngine.stop();
    await this.updateSystemAudioHapticsEngine();
    this.appendAudioDebugLines([`[SystemHaptics] restarted after persona transition persona=${mode}`]);
  }

  private isBridgeRenderEndpointUnavailableError(error: unknown): boolean {
    const message = error instanceof Error ? error.message : String(error);
    return message.includes('Render endpoint matching') && message.includes('was not found');
  }

  /** The audio helper found the bridge's endpoint, but turned off in Windows Sound settings. */
  private isBridgeEndpointDisabledError(error: unknown): boolean {
    const message = error instanceof Error ? error.message : String(error);
    return message.includes('is disabled in Windows Sound settings');
  }

  private async readAudioDebugEvents(): Promise<void> {
    if (!AUDIO_DEBUG_DIAGNOSTICS_ENABLED) {
      return;
    }
    if (!this.device) {
      return;
    }

    try {
      const debug = parseAudioDebugReport(await this.device.getFeatureReport(REPORT_ID.AUDIO_DEBUG, REPORT_LENGTH));
      this.audioDebugDroppedCount = debug.droppedCount;
      this.appendAudioDebugLines(debug.events.map(formatAudioDebugEvent));
    } catch {
      // Keep diagnostics best-effort so normal status polling is not blocked.
    }
  }

  private async readAudioDebugStats(): Promise<void> {
    if (!AUDIO_DEBUG_DIAGNOSTICS_ENABLED) {
      return;
    }
    if (!this.device) {
      return;
    }

    try {
      const stats = parseAudioStatsReport(await this.device.getFeatureReport(REPORT_ID.AUDIO_STATS, REPORT_LENGTH));
      this.audioDebugStats = stats;
      const signature = JSON.stringify(stats);
      if (signature !== this.lastAudioStatsSignature) {
        this.lastAudioStatsSignature = signature;
        this.appendAudioDebugLines([formatAudioStats(stats)]);
      }
    } catch {
      // Keep diagnostics best-effort so normal status polling is not blocked.
    }
  }

  private async readAudioDebugThrottled(force = false): Promise<void> {
    if (!AUDIO_DEBUG_DIAGNOSTICS_ENABLED) {
      return;
    }
    const now = Date.now();
    if (!force && now - this.lastAudioDebugReadAt < AUDIO_DEBUG_READ_INTERVAL_MS) {
      return;
    }
    this.lastAudioDebugReadAt = now;
    await this.readAudioDebugEvents();
    await this.readAudioDebugStats();
  }

  private appendTriggerTraceLines(lines: string[]): void {
    if (lines.length === 0) {
      return;
    }

    this.triggerTraceLines.push(...lines);
    if (this.triggerTraceLines.length > TRIGGER_TRACE_LOG_LINE_LIMIT) {
      this.triggerTraceLines = this.triggerTraceLines.slice(-TRIGGER_TRACE_LOG_LINE_LIMIT);
    }
    this.snapshot = {
      ...this.snapshot,
      diagnostics: this.withAudioDebugDiagnostics(this.snapshot.diagnostics)
    };
  }

  private async readTriggerTraceThrottled(force = false): Promise<void> {
    if (!TRIGGER_TRACE_DIAGNOSTICS_ENABLED) {
      return;
    }
    if (!this.device) {
      return;
    }
    if (this.triggerTraceSupported === false) {
      return;
    }
    const now = Date.now();
    if (!force && now - this.lastTriggerTraceReadAt < TRIGGER_TRACE_READ_INTERVAL_MS) {
      return;
    }
    this.lastTriggerTraceReadAt = now;

    try {
      const lines: string[] = [];
      for (let readIndex = 0; readIndex < TRIGGER_TRACE_MAX_READS_PER_POLL; readIndex += 1) {
        const trace = parseTriggerTraceReport(await this.device.getFeatureReport(REPORT_ID.TRIGGER_TRACE, REPORT_LENGTH));
        this.triggerTraceSupported = true;
        this.triggerTraceDroppedCount = trace.droppedCount;
        if (trace.events.length === 0) {
          break;
        }
        lines.push(...trace.events.map(formatTriggerTraceEvent));
      }
      this.appendTriggerTraceLines(lines);
    } catch {
      this.triggerTraceSupported = false;
    }
  }

  private appendFeedbackTraceLines(lines: string[]): void {
    if (lines.length === 0) {
      return;
    }

    this.feedbackTraceLines.push(...lines);
    if (this.feedbackTraceLines.length > FEEDBACK_TRACE_LOG_LINE_LIMIT) {
      this.feedbackTraceLines = this.feedbackTraceLines.slice(-FEEDBACK_TRACE_LOG_LINE_LIMIT);
    }
    this.snapshot = {
      ...this.snapshot,
      diagnostics: this.withAudioDebugDiagnostics(this.snapshot.diagnostics)
    };
  }

  private async readFeedbackTraceThrottled(force = false): Promise<void> {
    if (!FEEDBACK_TRACE_DIAGNOSTICS_ENABLED) {
      return;
    }
    if (!this.device) {
      return;
    }
    if (this.feedbackTraceSupported === false) {
      return;
    }
    const now = Date.now();
    if (!force && now - this.lastFeedbackTraceReadAt < FEEDBACK_TRACE_READ_INTERVAL_MS) {
      return;
    }
    this.lastFeedbackTraceReadAt = now;

    try {
      const lines: string[] = [];
      for (let readIndex = 0; readIndex < FEEDBACK_TRACE_MAX_READS_PER_POLL; readIndex += 1) {
        const trace = parseFeedbackTraceReport(await this.device.getFeatureReport(REPORT_ID.FEEDBACK_TRACE, REPORT_LENGTH));
        this.feedbackTraceSupported = true;
        this.feedbackTraceDroppedCount = trace.droppedCount;
        if (trace.events.length === 0) {
          break;
        }
        lines.push(...trace.events.map(formatFeedbackTraceEvent));
      }
      this.appendFeedbackTraceLines(lines);
    } catch {
      this.feedbackTraceSupported = false;
    }
  }

  private async ensureFirmwareLogFile(directory: string): Promise<string> {
    if (this.firmwareLogPath) {
      return this.firmwareLogPath;
    }

    await fsPromises.mkdir(directory, { recursive: true });
    const timestamp = new Date().toISOString().replace(/[:.]/g, '-');
    for (let suffix = 0; suffix < 100; suffix += 1) {
      const suffixText = suffix === 0 ? '' : `-${suffix}`;
      const candidate = path.join(directory, `ds5-bridge-firmware-${timestamp}${suffixText}.log`);
      try {
        await fsPromises.writeFile(candidate, new Uint8Array(), { flag: 'wx' });
        this.firmwareLogPath = candidate;
        return candidate;
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'EEXIST') {
          throw error;
        }
      }
    }
    throw new Error('Could not create a unique firmware log file.');
  }

  private async readFirmwareLog(): Promise<void> {
    const directory = this.settingsStore.get().firmwareLogDirectory;
    if (!directory || !this.device || this.firmwareLogLastError || this.firmwareLogEnabled === false) {
      return;
    }

    for (let readIndex = 0; readIndex < FIRMWARE_LOG_MAX_READS_PER_POLL; readIndex += 1) {
      let log;
      try {
        log = parseFirmwareLogReport(
          await this.device.getFeatureReport(REPORT_ID.FIRMWARE_LOG, REPORT_LENGTH)
        );
      } catch {
        return;
      }

      this.firmwareLogEnabled = log.enabled;
      this.firmwareLogDroppedBytes = log.droppedBytes;
      if (!log.enabled) {
        return;
      }

      try {
        const logPath = await this.ensureFirmwareLogFile(directory);
        if (log.bytes.length > 0) {
          await fsPromises.appendFile(logPath, Buffer.from(log.bytes));
        }
      } catch (error) {
        this.firmwareLogLastError = error instanceof Error ? error.message : String(error);
        return;
      }

      if (log.bytes.length === 0) {
        return;
      }
    }
  }

  private async readAudioStatus(): Promise<void> {
    if (!this.device) {
      this.audioStatus = null;
      this.publishAudioDiagnosticsSnapshot();
      return;
    }

    try {
      const status = parseAudioStatusReport(
        await this.device.getFeatureReport(REPORT_ID.AUDIO_STATUS, REPORT_LENGTH)
      );
      this.audioStatus = status;
      this.lastAudioStatusReadAt = Date.now();
    } catch {
      this.audioStatus = null;
    }
    this.publishAudioDiagnosticsSnapshot();
  }

  private async readAudioStatusThrottled(force = false, intervalMs = AUDIO_STATUS_READ_INTERVAL_MS): Promise<void> {
    if (!force && Date.now() - this.lastAudioStatusReadAt < intervalMs) {
      return;
    }
    await this.readAudioStatus();
  }

  private publishAudioDiagnosticsSnapshot(): void {
    this.snapshot = {
      ...this.snapshot,
      diagnostics: this.withAudioDebugDiagnostics(this.snapshot.diagnostics)
    };
    if (this.snapshot.status) {
      this.emitSnapshot();
    }
  }

  private audioControls(settings: CompanionSettings) {
    return invokeBridgeCore<{
      powerSaving: boolean; gainLimit: number; hapticsGain: number; classicGain: number;
      triggerIntensity: number; brightness: number; batteryMode: number; systemHaptics: boolean;
      firmwareHaptics: number; hapticsPayload: number[];
    }>('audio.controls', {
      settings: {
        controllerPowerSavingEnabled: settings.controllerPowerSavingEnabled,
        feedbackBoostEnabled: settings.feedbackBoostEnabled,
        hapticsEnabled: settings.hapticsEnabled,
        hapticsGainPercent: settings.hapticsGainPercent,
        classicRumbleEnabled: settings.classicRumbleEnabled,
        classicRumbleGainPercent: settings.classicRumbleGainPercent,
        adaptiveTriggersEnabled: settings.adaptiveTriggersEnabled,
        triggerEffectIntensityPercent: settings.triggerEffectIntensityPercent,
        lightbarEnabled: settings.lightbarEnabled,
        lightbarBrightnessPercent: settings.lightbarBrightnessPercent,
        lightbarBatteryMode: settings.lightbarBatteryMode,
        audioReactiveHapticsEnabled: settings.audioReactiveHapticsEnabled,
        audioReactiveHapticsMode: settings.audioReactiveHapticsMode,
        audioReactiveHapticsGainPercent: settings.audioReactiveHapticsGainPercent,
        audioReactiveHapticsBassFocus: settings.audioReactiveHapticsBassFocus,
        audioReactiveHapticsResponse: settings.audioReactiveHapticsResponse,
        audioReactiveHapticsAttack: settings.audioReactiveHapticsAttack,
        audioReactiveHapticsRelease: settings.audioReactiveHapticsRelease
      },
      headset: Boolean(this.audioStatus?.headsetPlugged),
      passthrough: this.systemAudioHapticsPassthroughActive
    });
  }

  private isControllerPowerSavingActive(settings: CompanionSettings): boolean {
    return this.audioControls(settings).powerSaving;
  }

  private feedbackGainMax(settings: CompanionSettings): number {
    return this.audioControls(settings).gainLimit;
  }

  private effectiveHapticsGain(settings: CompanionSettings): number {
    return this.audioControls(settings).hapticsGain;
  }

  private effectiveClassicRumbleGain(settings: CompanionSettings): number {
    return this.audioControls(settings).classicGain;
  }

  private effectiveTriggerEffectIntensity(settings: CompanionSettings): number {
    return this.audioControls(settings).triggerIntensity;
  }

  private audioReactiveHapticsSupported(): boolean {
    return Boolean(this.snapshot.status?.firmwareFlags.audioReactiveHapticsControl);
  }

  private systemAudioHapticsSupported(): boolean {
    return this.audioReactiveHapticsSupported();
  }

  private systemAudioHapticsDesired(settings: CompanionSettings): boolean {
    return this.audioControls(settings).systemHaptics;
  }

  private systemAudioHapticsConfig(settings: CompanionSettings): SystemAudioHapticsConfig {
    return {
      source: settings.audioReactiveHapticsSource,
      gainPercent: settings.audioReactiveHapticsGainPercent,
      bassFocus: settings.audioReactiveHapticsBassFocus,
      response: settings.audioReactiveHapticsResponse,
      attack: settings.audioReactiveHapticsAttack,
      release: settings.audioReactiveHapticsRelease
    };
  }

  private async applyAudioReactiveHapticsSettings(
    settings: CompanionSettings,
    expectSettingsRevisionChange: boolean
  ): Promise<void> {
    if (!this.audioReactiveHapticsSupported()) {
      return;
    }
    const controls = this.audioControls(settings);
    await this.sendCommand(
      COMMAND_ID.SET_AUDIO_REACTIVE_HAPTICS,
      controls.firmwareHaptics,
      {
        expectSettingsRevisionChange,
        extraPayload: controls.hapticsPayload
      }
    );
  }

  private effectiveLightbarBrightness(settings: CompanionSettings): number {
    return this.audioControls(settings).brightness;
  }

  private effectiveLightbarBatteryMode(settings: CompanionSettings): number {
    return this.audioControls(settings).batteryMode;
  }

  private async applyControllerPowerSavingSensitiveSettings(
    settings: CompanionSettings,
    expectSettingsRevisionChange: boolean
  ): Promise<void> {
    await this.runFirmwarePlan('power-saving', settings, expectSettingsRevisionChange);
  }

  private async syncControllerPowerSavingState(settings: CompanionSettings): Promise<void> {
    const active = this.isControllerPowerSavingActive(settings);
    if (this.controllerPowerSavingActive === active) {
      return;
    }
    const previousActive = this.controllerPowerSavingActive;
    this.controllerPowerSavingActive = active;
    if (previousActive === null || this.reapplyActive || this.snapshot.state !== 'connected') {
      return;
    }
    await this.applyControllerPowerSavingSensitiveSettings(settings, true);
    this.emitSnapshot();
  }

  async setHapticsGain(percent: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('hapticsGain', percent);
  }

  async setHapticsEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('hapticsEnabled', enabled);
  }

  async setHapticsBufferLength(length: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('hapticsBuffer', length);
  }

  async setClassicRumbleGain(percent: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('classicGain', percent);
  }

  async setFeedbackBoostEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('feedbackBoost', enabled);
  }

  async setClassicRumbleEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('classicEnabled', enabled);
  }

  async setClassicRumbleV1Enabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('classicV1', enabled);
  }

  async setTriggerEffectIntensity(percent: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('triggerIntensity', percent);
  }

  async setTriggerTestMode(mode: TriggerTestMode): Promise<BridgeSnapshot> {
    return this.runSettingAction('triggerTestMode', mode);
  }

  async setAdaptiveTriggersEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('adaptiveTriggers', enabled);
  }

  async setSpeakerVolume(percent: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('speakerVolume', percent);
  }

  async setSpeakerGainLevel(level: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('speakerGain', level);
  }

  async setSpeakerGainAutoEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('speakerGainAuto', enabled);
  }

  async setHeadphonesOnlyEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('headphonesOnly', enabled);
  }

  async setSpeakerEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('speakerEnabled', enabled);
  }

  async setMicVolume(percent: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('micVolume', percent);
  }

  async setMicMute(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('micMute', enabled);
  }

  async setAudioReactiveHapticsConfig(config: Partial<AudioReactiveHapticsConfig>): Promise<BridgeSnapshot> {
    const gainPercent = config.gainPercent;
    return this.runSettingAction('audioReactive', {
      ...config,
      ...(typeof gainPercent === 'number' && !Number.isFinite(gainPercent) ? { gainPercent: 'non-finite' } : {})
    });
  }

  async setDuplexMicEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('duplexMic', enabled);
  }

  async setLightbarColor(color: string, brightnessPercent: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('lightbarColor', color, brightnessPercent);
  }

  async setLightbarOverrideEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('lightbarOverride', enabled);
  }

  async setLightbarEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('lightbarEnabled', enabled);
  }

  async setMuteButtonAction(
    mode: MuteButtonMode,
    usage: number,
    modifiers: number,
    behavior: MuteKeyboardBehavior,
    chordStarterEnabled = false
  ): Promise<BridgeSnapshot> {
    return this.runSettingAction('muteButton', mode, usage, modifiers, behavior, chordStarterEnabled);
  }

  async setLedEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('led', enabled);
  }

  async setPlayerLedEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('playerLed', enabled);
  }

  async setRadialDeadzones(leftPercent: number, rightPercent: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('radialDeadzones', leftPercent, rightPercent);
  }

  async setAudioInterleave(
    maxConsecutiveAudioSends: number,
    stateMaxAgeUs: number
  ): Promise<BridgeSnapshot> {
    return this.runSettingAction('audioInterleave', maxConsecutiveAudioSends, stateMaxAgeUs);
  }

  async setLightbarRestoreEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('lightbarRestore', enabled);
  }

  async setLightbarBatteryMode(mode: LightbarBatteryMode): Promise<BridgeSnapshot> {
    return this.runSettingAction('lightbarBatteryMode', mode);
  }

  async setIdleDisconnectEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('idleDisconnect', enabled);
  }

  private async dispatchInputShortcutAction(event: InputShortcutEvent): Promise<void> {
    if (event.kind === 'chord-function') {
      await this.dispatchChordFunctionSlot(event.slot);
      return;
    }
    if (event.kind === 'touchpad-gesture') {
      await this.dispatchTouchpadGestureSlot(event.slot);
      return;
    }
    await this.dispatchShortcutAction(event.event);
  }

  private async dispatchTouchpadGestureSlot(slot: number): Promise<void> {
    const settings = this.settingsStore.get();
    const gesture = settings.touchpadSettings?.gestures?.[slot] ?? settings.touchpadSettings?.gestures?.[0];
    if (!gesture) {
      return;
    }
    await this.executeTouchpadGesture(gesture);
  }

  async executeTouchpadGesture(gesture: TouchpadGesture): Promise<void> {
    switch (gesture.actionType) {
      case 'windows-shortcut': {
        const match = GESTURE_WINDOWS_SHORTCUTS.find((s) => s.value === gesture.actionValue);
        const keys = match?.keys ?? (gesture.actionValue === 'toggle-hdr' ? ['WIN', 'ALT', 'B'] : ['WIN', 'SHIFT', 'S']);
        const codes = keys.map(virtualKeyCodeFor).filter((code): code is number => code !== null);
        if (codes.length > 0) {
          await this.typeChordKeys('touchpad-gesture', codes);
        }
        return;
      }
      case 'media': {
        const key = MEDIA_ACTION_KEY_CODES[gesture.actionValue as Extract<ChordFunction, { type: 'media' }>['action']];
        if (key) {
          await this.typeChordKeys('touchpad-gesture', [key]);
        }
        return;
      }
      case 'custom-keys': {
        const keys = parseCustomKeysString(gesture.actionValue);
        const codes = keys.map(virtualKeyCodeFor).filter((code): code is number => code !== null);
        if (codes.length > 0) {
          await this.typeChordKeys('touchpad-gesture', codes);
        }
        return;
      }
      case 'button': {
        this.appendAudioDebugLines([`[Touchpad] gesture triggered button remap: ${gesture.actionValue}`]);
        return;
      }
    }
  }

  private async dispatchShortcutAction(event: ShortcutEvent): Promise<void> {
    const handler = this.shortcutActionHandlers[event];
    if (handler) {
      await handler();
    }
  }

  private async dispatchChordFunctionSlot(slot: number): Promise<void> {
    const settings = this.settingsStore.get();
    const assignment = settings.chordAssignments[slot];
    if (!assignment) {
      return;
    }
    const func = settings.chordFunctions.find((candidate) => candidate.id === assignment.functionId);
    if (!func) {
      return;
    }
    await this.executeChordFunction(func);
  }

  private async executeChordFunction(func: ChordFunction): Promise<void> {
    switch (func.type) {
      case 'keyboard': {
        const codes = func.keys.map(virtualKeyCodeFor).filter((code): code is number => code !== null);
        if (codes.length !== func.keys.length || codes.length === 0) {
          this.appendAudioDebugLines([`[Chords] keyboard function id=${func.id} has unmapped keys: ${func.keys.join('+')}`]);
          return;
        }
        await this.typeChordKeys(func.id, codes);
        return;
      }
      case 'media':
        await this.typeChordKeys(func.id, [MEDIA_ACTION_KEY_CODES[func.action]]);
        return;
      case 'controller-setting':
        await this.executeChordControllerSettingAction(func.action, func.stepPercent);
        return;
    }
  }

  /** Types through the resident keyboard helper; a key press that could not be sent is logged, never thrown. */
  private async typeChordKeys(functionId: string, codes: number[]): Promise<void> {
    try {
      await this.keyboardInput.tap(codes);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.appendAudioDebugLines([`[Chords] function id=${functionId} not sent: ${message}`]);
    }
  }

  private async executeChordControllerSettingAction(
    action: Extract<ChordFunction, { type: 'controller-setting' }>['action'],
    stepPercent: number
  ): Promise<void> {
    const settings = this.settingsStore.get();
    const effect = invokeBridgeCore<
      | { kind: 'audio-haptics' | 'lightbar-override' | 'mic-mute'; enabled: boolean }
      | { kind: 'speaker' | 'mic' | 'haptics' | 'rumble' | 'triggers' | 'lighting'; value: number }
      | { kind: 'sleep' | 'battery' }
      | { kind: 'persona'; mode: HostPersonaMode }
      | null
    >('audio.controllerShortcut', { action, step: normalizeChordControllerSettingStepPercent(stepPercent), settings });
    if (!effect) return;
    switch (effect.kind) {
      case 'audio-haptics':
        await this.setAudioReactiveHapticsConfig({ enabled: effect.enabled });
        break;
      case 'lightbar-override':
        await this.setLightbarOverrideEnabled(effect.enabled);
        break;
      case 'mic-mute':
        await this.setMicMute(effect.enabled);
        this.emitMicMuteToast(this.settingsStore.get().micMuted);
        break;
      case 'sleep':
        await this.sleepController();
        break;
      case 'battery':
        this.emitBatteryLevelToast();
        break;
      case 'persona':
        await this.setHostPersonaMode(effect.mode);
        break;
      case 'speaker':
        await this.setSpeakerVolume(effect.value);
        break;
      case 'mic':
        await this.setMicVolume(effect.value);
        break;
      case 'haptics':
        await this.setHapticsGain(effect.value);
        break;
      case 'rumble':
        await this.setClassicRumbleGain(effect.value);
        break;
      case 'triggers':
        await this.setTriggerEffectIntensity(effect.value);
        break;
      case 'lighting':
        await this.setLightbarColor(settings.lightbarColor, effect.value);
        break;
    }
  }

  /** Asked for with a chord, so it shows whatever the notification settings say. */
  private emitBatteryLevelToast(): void {
    const status = this.snapshot.status;
    if (!status?.controllerConnected) {
      return;
    }
    this.emit('toast', {
      title: 'DS5 Bridge',
      body: status.batteryPercent === null
        ? 'Controller battery level is not available yet'
        : `Controller battery: ${controllerBatteryText(status.batteryPercent, status.rawPowerState)}`
    } satisfies BridgeToast);
  }

  private async applyControllerVolumeShortcut(deltaPercent: number): Promise<void> {
    const settings = this.settingsStore.get();
    if (!settings.speakerVolumeShortcutEnabled || !settings.speakerEnabled) {
      return;
    }

    const nextVolume = Math.max(0, Math.min(100, settings.speakerVolumePercent + deltaPercent));
    if (nextVolume === settings.speakerVolumePercent) {
      return;
    }

    await this.setSpeakerVolume(nextVolume);
  }

  private async applySleepShortcut(): Promise<void> {
    if (!this.settingsStore.get().sleepKeybindEnabled) {
      return;
    }
    await this.sleepController();
  }

  private async applyControllerMicMuteEvent(micMuted: boolean): Promise<void> {
    const settings = this.settingsStore.get();
    if (!settings.duplexMicEnabled || settings.muteButtonMode !== 'normal') {
      return;
    }
    this.snapshot.settings = this.settingsStore.update(customSettingUpdate({ micMuted }));
    if (this.snapshot.status) {
      this.snapshot.status.micMuted = micMuted;
    }
    this.emitSnapshot();
    this.emitMicMuteToast(micMuted);
    void this.updateMicKeepaliveEngine(Boolean(this.snapshot.status?.controllerConnected));
  }

  async setIdleDisconnectTimeoutMinutes(minutes: number): Promise<BridgeSnapshot> {
    return this.runSettingAction('idleTimeout', minutes);
  }

  async setUsbSuspendDisconnectEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('usbSuspendDisconnect', enabled);
  }

  async setDockPowerOffEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('dockPowerOff', enabled);
  }

  async setWakeOnConnectEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('wakeOnConnect', enabled);
  }

  async setSleepKeybindEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('sleepKeybind', enabled);
  }

  async setSpeakerVolumeShortcutEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('speakerVolumeShortcut', enabled);
  }

  async setControllerPowerSavingEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('powerSaving', enabled);
  }

  setUiScalePercent(value: UiScalePercent): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      uiScalePercent: normalizeUiScalePercent(value)
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  setUiTextScalePercent(value: UiTextScalePercent): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      uiTextScalePercent: normalizeUiTextScalePercent(value)
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  setUiLocale(value: UiLocalePreference): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      uiLocale: normalizeUiLocalePreference(value)
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  setUiThemePreset(value: UiThemePreset): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      uiThemePreset: normalizeUiThemePreset(value)
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  setLaunchAtStartupEnabled(enabled: boolean): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      launchAtStartupEnabled: enabled
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  setStartHiddenEnabled(enabled: boolean): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      startHiddenEnabled: enabled
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  setShowBatteryPercentTrayIcon(enabled: boolean): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      showBatteryPercentTrayIcon: enabled
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  setCloseButtonQuits(enabled: boolean): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      closeButtonQuits: enabled
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  /** Records that the one-time Kitsune Input offer was shown; there is no way to clear it. */
  markKitsuneInputLaunchOfferShown(): BridgeSnapshot {
    this.snapshot.settings = this.settingsStore.update({
      kitsuneInputLaunchOfferShown: true
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setPollingRateMode(mode: PollingRateMode): Promise<BridgeSnapshot> {
    return this.runSettingAction('pollingRate', mode);
  }

  async sleepController(): Promise<BridgeSnapshot> {
    await this.sendCommand(COMMAND_ID.SLEEP_CONTROLLER, 0, {
      throwOnCommandError: false
    });
    return this.getSnapshot();
  }

  async requestControllerScan(): Promise<BridgeSnapshot> {
    await this.sendCommand(COMMAND_ID.REQUEST_CONTROLLER_SCAN, 0);
    return this.getSnapshot();
  }

  async forgetControllerPairings(): Promise<BridgeSnapshot> {
    await this.sendCommand(COMMAND_ID.FORGET_CONTROLLER_PAIRINGS, 0);
    return this.getSnapshot();
  }

  async forgetControllerPairing(bluetoothAddress: string): Promise<BridgeSnapshot> {
    await this.sendCommand(COMMAND_ID.FORGET_CONTROLLER_PAIRING, 0, {
      extraPayload: bluetoothAddressPayload(bluetoothAddress)
    });
    return this.getSnapshot();
  }

  // UF2 mode from the app needs this computer's enrolled key and a face-button
  // sequence entered on the controller; see the coordinator for the flow.
  async mountPicoBootloader(): Promise<void> {
    this.bootloaderConfirmationCancelled = false;
    let authorizationTransport: WinUsbCompanionTransport | null = null;
    const boundTransport = async (): Promise<WinUsbCompanionTransport> => {
      if (!authorizationTransport) {
        await this.ensureCompanionDevice({ allowProtocolMismatch: true });
        authorizationTransport = this.device;
      }
      if (!authorizationTransport || this.device !== authorizationTransport) {
        throw new Error('No companion bridge is connected.');
      }
      return authorizationTransport;
    };
    const readFeatureReport = async (reportId: number, length: number): Promise<number[]> => {
      return (await boundTransport()).getFeatureReport(reportId, length);
    };
    const coordinator = new PicoBootloaderAuthorizationCoordinator({
      store: this.bootloaderAuthorizationStore,
      // Every firmware answers the ACK report, so its header gives the
      // protocol even when the status report is incompatible.
      firmwareProtocolVersion: async () => readReportProtocolVersion(
        await readFeatureReport(REPORT_ID.ACK, REPORT_LENGTH),
        REPORT_ID.ACK
      ),
      readFeatureReport: (reportId, length) => readFeatureReport(reportId, length),
      sendCommand: async (commandId, value, options = {}) => this.sendCommand(commandId, value, {
        ...options,
        expectedTransport: await boundTransport(),
        allowProtocolMismatch: true
      }),
      showConfirmation: (presentation) => {
        this.bootloaderConfirmation = presentation;
        this.emitSnapshot();
      },
      hideConfirmation: () => {
        this.bootloaderConfirmation = null;
        this.emitSnapshot();
      },
      confirmationCancelled: () => this.bootloaderConfirmationCancelled,
      delay: (milliseconds) => new Promise<void>((resolve) => {
        setTimeout(resolve, milliseconds);
      }),
      now: () => Date.now()
    });
    await coordinator.enter();
  }

  cancelBootloaderConfirmation(): BridgeSnapshot {
    this.bootloaderConfirmationCancelled = true;
    return this.getSnapshot();
  }

  getWakeOnLan(): Promise<WakeOnLanMetadata> {
    return this.wakeOnLan.get();
  }

  getWakeOnLanTargets(refresh = false): Promise<WakeOnLanTarget[]> {
    return this.wakeOnLan.listTargets(refresh);
  }

  /** Read-only Windows checks for the adapter being set up; never needs the bridge. */
  getWakeOnLanReadiness(targetMac: unknown, refresh = false): Promise<WakeOnLanReadiness> {
    return this.wakeOnLanReadiness.get(targetMac, refresh);
  }

  configureWakeOnLan(input: WakeOnLanConfigurationInput): Promise<WakeOnLanMetadata> {
    return this.wakeOnLan.configure(input);
  }

  setWakeOnLanEnabled(enabled: boolean): Promise<WakeOnLanMetadata> {
    return this.wakeOnLan.setEnabled(enabled);
  }

  forgetWakeOnLan(): Promise<WakeOnLanMetadata> {
    return this.wakeOnLan.forget();
  }

  cancelWakeOnLan(): Promise<void> {
    return this.wakeOnLan.cancel();
  }

  private wakeOnLanSession(): WakeOnLanBridgeSession | null {
    const bridgeId = this.snapshot.diagnostics.deviceIdentity?.bridgeId;
    if (!this.device || this.snapshot.state !== 'connected' || !bridgeId) {
      return null;
    }
    return {
      bridgeId,
      protocolVersion: this.snapshot.diagnostics.protocolVersion,
      controllerConnected: Boolean(this.snapshot.status?.controllerConnected)
    };
  }

  private readWakeOnLanStatus(bridgeId?: string): Promise<number[]> {
    return this.enqueueBridgeEffect('command', async () => {
      if (!this.device || (bridgeId !== undefined && this.wakeOnLanSession()?.bridgeId !== bridgeId)) {
        throw new WakeOperationError(WAKE_ON_LAN_CONNECTION_LOST_MESSAGE);
      }
      return this.device.getFeatureReport(REPORT_ID.WAKE_ON_LAN, REPORT_LENGTH);
    });
  }

  private async sendWakeOnLanCommand(operation: number, payload: Uint8Array, bridgeId?: string): Promise<void> {
    const transport = this.device;
    if (!transport || (bridgeId !== undefined && this.wakeOnLanSession()?.bridgeId !== bridgeId)) {
      throw new WakeOperationError(WAKE_ON_LAN_CONNECTION_LOST_MESSAGE);
    }
    const ack = await this.sendCommand(COMMAND_ID.WAKE_ON_LAN, operation, {
      extraPayload: payload,
      expectedTransport: transport,
      deferredAckTimeoutMs: WAKE_ON_LAN_ACK_TIMEOUT_MS,
      throwOnCommandError: false
    }).catch((error: unknown) => {
      if (this.device !== transport) throw new WakeOperationError(WAKE_ON_LAN_CONNECTION_LOST_MESSAGE);
      throw error;
    });
    if (ack.resultCode !== ACK_RESULT.OK) {
      throw wakeOnLanAckError(ack.resultCode);
    }
  }

  async setNotifyControllerConnection(enabled: boolean): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ notifyControllerConnection: enabled });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setNotifyLowBattery(enabled: boolean): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ notifyLowBattery: enabled });
    this.lowBatteryToastActive = false;
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setNotifyPersonaChange(enabled: boolean): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ notifyPersonaChange: enabled });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setNotifyMicMute(enabled: boolean): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ notifyMicMute: enabled });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  /** For a mute change made on the controller, by its button or a chord. */
  private emitMicMuteToast(micMuted: boolean): void {
    if (!this.settingsStore.get().notifyMicMute) {
      return;
    }
    this.emit('toast', {
      title: 'DS5 Bridge',
      body: micMuted ? 'Controller mic muted' : 'Controller mic unmuted'
    } satisfies BridgeToast);
  }

  async testNotification(): Promise<BridgeSnapshot> {
    this.emit('toast', {
      title: 'DS5 Bridge',
      body: 'Notifications are working.'
    } satisfies BridgeToast);
    return this.getSnapshot();
  }

  async testHaptics(): Promise<BridgeSnapshot> {
    if (this.hapticsTestInFlight) {
      return this.hapticsTestInFlight;
    }
    const test = this.runHapticsTest().finally(() => {
      this.hapticsTestInFlight = null;
    });
    this.hapticsTestInFlight = test;
    return test;
  }

  // Failures reject with guidance the app shows next to the test button.
  private async runHapticsTest(): Promise<BridgeSnapshot> {
    const transition = this.hostPersonaTransitionSnapshot();
    if (transition) {
      this.appendAudioDebugLines([`[HostBridge] test haptics skipped: switching to ${transition.to}`]);
      throw new Error(TEST_HAPTICS_SWITCHING_MESSAGE);
    }

    const settings = this.settingsStore.get();
    const hostPersonaMode = this.currentHostPersonaMode();
    // System Audio Haptics writes the same bridge frames, so pause it while
    // the pattern plays rather than interleave the two.
    this.hapticsTestActive = true;
    try {
      await this.systemAudioHapticsEngine.stop();
      await this.playHapticsTestWhenEndpointReady(settings.hapticsGainPercent, hostPersonaMode);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.appendAudioDebugLines([
        `[HostBridge] test haptics failed persona=${hostPersonaMode} error=${message}`
      ]);
      throw new Error(
        this.isBridgeEndpointDisabledError(error)
          ? TEST_HAPTICS_ENDPOINT_DISABLED_MESSAGE
          : this.isBridgeRenderEndpointUnavailableError(error)
            ? TEST_HAPTICS_ENDPOINT_UNAVAILABLE_MESSAGE
            : TEST_HAPTICS_FAILED_MESSAGE,
        { cause: error }
      );
    } finally {
      this.hapticsTestActive = false;
      try {
        await this.updateSystemAudioHapticsEngine();
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        this.appendAudioDebugLines([`[SystemHaptics] resume after test haptics failed: ${message}`]);
      }
    }
    return this.getSnapshot();
  }

  // Right after a persona switch the bridge's audio endpoint can appear a
  // moment after its HID interface, so a missing endpoint gets a short wait.
  private async playHapticsTestWhenEndpointReady(
    gainPercent: number,
    hostPersonaMode: HostPersonaMode
  ): Promise<void> {
    const deadline = Date.now() + TEST_HAPTICS_ENDPOINT_WAIT_MS;
    for (;;) {
      try {
        await playBridgeHapticsTestPattern(gainPercent, hostPersonaMode);
        return;
      } catch (error) {
        if (!this.isBridgeRenderEndpointUnavailableError(error) || Date.now() >= deadline) {
          throw error;
        }
      }
      await new Promise<void>((resolve) => {
        setTimeout(resolve, TEST_HAPTICS_ENDPOINT_RETRY_MS);
      });
    }
  }

  async testSpeaker(): Promise<BridgeSnapshot> {
    const settings = this.settingsStore.get();
    await playBridgeSpeakerTestTone(settings.speakerVolumePercent, this.currentHostPersonaMode());
    return this.getSnapshot();
  }

  async testClassicRumble(): Promise<BridgeSnapshot> {
    await this.sendCommand(COMMAND_ID.TEST_CLASSIC_RUMBLE, 0, { throwOnCommandError: false });
    return this.getSnapshot();
  }

  async testAdaptiveTriggers(
    mode = this.settingsStore.get().triggerTestMode,
    target: TriggerTestTarget = 'both'
  ): Promise<BridgeSnapshot> {
    const value = triggerTestModeValue(mode) | (triggerTestTargetValue(target) << 8);
    await this.sendCommand(COMMAND_ID.TEST_ADAPTIVE_TRIGGERS, value, {
      throwOnCommandError: false
    });
    return this.getSnapshot();
  }

  async setHostPersonaMode(mode: HostPersonaMode): Promise<BridgeSnapshot> {
    return this.runSettingAction('hostPersona', mode);
  }

  async previewAdaptiveTriggerEffect(effect: AdaptiveTriggerPreviewEffect): Promise<BridgeSnapshot> {
    const normalized = normalizeAdaptiveTriggerPreviewEffect(effect);
    const value = triggerTestModeValue(normalized.mode) | (triggerTestTargetValue(normalized.target) << 8);
    await this.sendCommand(COMMAND_ID.PREVIEW_ADAPTIVE_TRIGGER_EFFECT, value, {
      extraPayload: [normalized.startPercent, normalized.wallPercent, normalized.forcePercent],
      throwOnCommandError: false
    });
    return this.getSnapshot();
  }

  async applyAdaptiveTriggerEffect(effect: AdaptiveTriggerPreviewEffect): Promise<BridgeSnapshot> {
    const normalized = normalizeAdaptiveTriggerPreviewEffect(effect);
    const value = triggerTestModeValue(normalized.mode) | (triggerTestTargetValue(normalized.target) << 8);
    await this.sendCommand(COMMAND_ID.APPLY_ADAPTIVE_TRIGGER_EFFECT, value, {
      extraPayload: [normalized.startPercent, normalized.wallPercent, normalized.forcePercent],
      throwOnCommandError: false
    });
    return this.getSnapshot();
  }

  async resetAdaptiveTriggers(): Promise<BridgeSnapshot> {
    await this.sendCommand(COMMAND_ID.RESET_ADAPTIVE_TRIGGERS, 0, { throwOnCommandError: false });
    return this.getSnapshot();
  }

  async restoreDefaults(): Promise<BridgeSnapshot> {
    return this.runSettingAction('restoreDefaults');
  }

  async applyPreset(presetId: BridgePresetId): Promise<BridgeSnapshot> {
    const normalizedPresetId = normalizeBridgePresetId(presetId);
    this.snapshot.settings = this.settingsStore.applyPreset(
      normalizedPresetId,
      normalizedPresetId === 'custom' ? undefined : PRESET_SETTINGS[normalizedPresetId]
    );
    if (this.snapshot.state === 'connected') {
      await this.applyCurrentSettings(this.snapshot.settings, false);
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async selectControllerProfile(
    profileId: string,
    options: { recordBinding?: boolean } = {}
  ): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.selectControllerProfile(profileId);
    if (options.recordBinding !== false && this.connectedControllerMac) {
      const selectedProfileId = this.snapshot.settings.selectedControllerProfileId;
      this.snapshot.settings = this.settingsStore.update({
        controllerBindings: {
          ...this.snapshot.settings.controllerBindings,
          [this.connectedControllerMac]: selectedProfileId
        }
      });
      this.bindingAppliedForMac = this.connectedControllerMac;
    }
    if (this.snapshot.state === 'connected') {
      await this.applyCurrentSettings(this.snapshot.settings, false);
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async saveControllerProfile(name?: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.saveControllerProfile(name);
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async updateControllerProfile(profileId: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.updateControllerProfile(profileId);
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async renameControllerProfile(profileId: string, name: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.renameControllerProfile(profileId, name);
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async deleteControllerProfile(profileId: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.deleteControllerProfile(profileId);
    if (this.snapshot.state === 'connected') {
      await this.applyCurrentSettings(this.snapshot.settings, false);
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setButtonRemap(buttonId: RemapButtonId, targetId: RemapButtonId): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.setButtonRemap(buttonId, targetId);
    if (this.snapshot.state === 'connected') {
      await this.applyButtonRemapping(this.snapshot.settings, true);
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async selectButtonRemappingProfile(profileId: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.selectButtonRemappingProfile(profileId);
    if (this.snapshot.state === 'connected') {
      await this.applyButtonRemapping(this.snapshot.settings, true);
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async saveButtonRemappingProfile(name?: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.saveButtonRemappingProfile(name);
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async updateButtonRemappingProfile(profileId: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.updateButtonRemappingProfile(profileId);
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async renameButtonRemappingProfile(profileId: string, name: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.renameButtonRemappingProfile(profileId, name);
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async deleteButtonRemappingProfile(profileId: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.deleteButtonRemappingProfile(profileId);
    if (this.snapshot.state === 'connected') {
      await this.applyButtonRemapping(this.snapshot.settings, true);
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async restoreButtonRemappingDefaults(): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.restoreButtonRemappingDefaults();
    if (this.snapshot.state === 'connected') {
      await this.applyButtonRemapping(this.snapshot.settings, true);
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  private handleForegroundChange(event: ForegroundProcessEvent): void {
    const result = invokeBridgeCore<{
      active: ActiveGameInfo | null;
      base: string | null;
      baseRemap: string | null;
      controller: string | null;
      remap: string | null;
      emit: boolean;
    }>('profiles.foreground', {
      settings: this.settingsStore.get(),
      executable: event.executableName,
      active: this.currentActiveGame,
      base: this.autoSwitchedBaseProfileId,
      baseRemap: this.autoSwitchedBaseRemapProfileId
    });
    this.currentActiveGame = result.active;
    this.autoSwitchedBaseProfileId = result.base;
    this.autoSwitchedBaseRemapProfileId = result.baseRemap;
    if (result.controller !== null) {
      void this.selectControllerProfile(result.controller, { recordBinding: false });
    }
    if (result.remap) {
      void this.selectButtonRemappingProfile(result.remap);
    }
    if (result.emit) {
      this.emitSnapshot();
    }
  }

  async setGameProfileAutoSwitchEnabled(enabled: boolean): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.setGameProfileAutoSwitchEnabled(enabled);
    const lastProc = this.gameProfileMonitor.getLastForegroundProcess();
    if (lastProc) {
      this.handleForegroundChange(lastProc);
    } else {
      this.emitSnapshot();
    }
    return this.getSnapshot();
  }

  async saveGameProfile(candidate: Omit<GameProfile, 'id'> & { id?: string }): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.saveGameProfile(candidate);
    const lastProc = this.gameProfileMonitor.getLastForegroundProcess();
    if (lastProc) {
      this.handleForegroundChange(lastProc);
    } else {
      this.emitSnapshot();
    }
    return this.getSnapshot();
  }

  async updateGameProfile(profile: GameProfile): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.updateGameProfile(profile);
    const lastProc = this.gameProfileMonitor.getLastForegroundProcess();
    if (lastProc) {
      this.handleForegroundChange(lastProc);
    } else {
      this.emitSnapshot();
    }
    return this.getSnapshot();
  }

  async deleteGameProfile(profileId: string): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.deleteGameProfile(profileId);
    if (this.currentActiveGame?.id === profileId) {
      this.currentActiveGame = null;
      if (this.autoSwitchedBaseProfileId) {
        const revert = this.autoSwitchedBaseProfileId;
        const revertRemap = this.autoSwitchedBaseRemapProfileId;
        this.autoSwitchedBaseProfileId = null;
        this.autoSwitchedBaseRemapProfileId = null;
        await this.selectControllerProfile(revert, { recordBinding: false });
        if (revertRemap) {
          await this.selectButtonRemappingProfile(revertRemap);
        }
      }
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async getRunningProcesses(): Promise<RunningProcessInfo[]> {
    const list = await this.gameProfileMonitor.listRunningProcesses();
    if (list.length > 0) {
      return list;
    }
    const sessions = await this.listAudioHapticsSessions();
    const seen = new Set<string>();
    const fallback: RunningProcessInfo[] = [];
    for (const session of sessions) {
      const exe = session.executableName?.trim();
      if (!exe || seen.has(exe.toLowerCase())) continue;
      seen.add(exe.toLowerCase());
      fallback.push({
        processId: session.processId,
        name: session.displayName || exe,
        executableName: exe,
        windowTitle: session.displayName
      });
    }
    return fallback;
  }

  async setEdgeProfileSwitchingBlocked(enabled: boolean): Promise<BridgeSnapshot> {
    return this.runSettingAction('edgeProfile', enabled);
  }

  async setChordConfiguration(functions: ChordFunction[], assignments: ChordAssignment[]): Promise<BridgeSnapshot> {
    return this.runSettingAction('chordConfiguration', functions, assignments);
  }

  async setChordFunctions(functions: ChordFunction[]): Promise<BridgeSnapshot> {
    return this.runSettingAction('chordFunctions', functions);
  }

  async setChordAssignments(assignments: ChordAssignment[]): Promise<BridgeSnapshot> {
    return this.runSettingAction('chordAssignments', assignments);
  }

  private async applyButtonRemapping(
    settings: CompanionSettings,
    expectSettingsRevisionChange: boolean
  ): Promise<void> {
    await this.sendCommand(COMMAND_ID.SET_BUTTON_REMAP, 0, {
      expectSettingsRevisionChange,
      extraPayload: buildButtonRemapPayload(settings.buttonRemappingDraft)
    });
  }

  private async applyTouchpadZoneSettings(
    settings: CompanionSettings,
    expectSettingsRevisionChange: boolean
  ): Promise<void> {
    const touchpad = settings.touchpadSettings ?? DEFAULT_TOUCHPAD_SETTINGS;
    const primaryGesture = touchpad.gestures?.[0];
    const actionTypeNum = primaryGesture?.actionType === 'media' ? 1
      : primaryGesture?.actionType === 'custom-keys' ? 2
      : primaryGesture?.actionType === 'button' ? 3 : 0;
    const actionTargetNum = primaryGesture?.actionType === 'button'
      ? touchpadTargetToProtocolId(primaryGesture.actionValue as any)
      : 0;
    const payload = buildTouchpadZonePayload({
      deadzonePercent: touchpad.deadzonePercent,
      zoneTargets: [
        touchpadTargetToProtocolId(touchpad.zoneMappings[1]),
        touchpadTargetToProtocolId(touchpad.zoneMappings[2]),
        touchpadTargetToProtocolId(touchpad.zoneMappings[3]),
        touchpadTargetToProtocolId(touchpad.zoneMappings[4])
      ],
      mode: touchpad.mode,
      sequence: primaryGesture?.sequence ?? [1, 2],
      actionType: actionTypeNum,
      actionTarget: actionTargetNum
    });
    await this.sendCommand(
      COMMAND_ID.SET_TOUCHPAD_ZONE_CONFIG,
      touchpad.enabled ? 1 : 0,
      {
        expectSettingsRevisionChange,
        extraPayload: payload
      }
    );
  }

  async setTouchpadZoneConfig(touchpadSettings: TouchpadSettings): Promise<BridgeSnapshot> {
    return this.runSettingAction('touchpad', touchpadSettings);
  }

  private async applyTurboSettings(
    settings: CompanionSettings,
    expectSettingsRevisionChange: boolean
  ): Promise<void> {
    const turbo = settings.turboSettings ?? DEFAULT_TURBO_SETTINGS;
    const payload = buildTurboConfigPayload({
      speedCps: turbo.speedCps,
      humanize: turbo.humanize,
      buttonsMask: turbo.buttonsMask
    });
    await this.sendCommand(
      COMMAND_ID.SET_TURBO_CONFIG,
      turbo.enabled ? 1 : 0,
      {
        expectSettingsRevisionChange,
        extraPayload: payload
      }
    );
  }

  async setTurboConfig(turboSettings: TurboSettings): Promise<BridgeSnapshot> {
    return this.runSettingAction('turbo', turboSettings);
  }

  async setGyroSettings(gyroSettings: GyroSettings): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ gyroSettings });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setStickCurveSettings(stickCurveSettings: StickCurveSettings): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ stickCurveSettings });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setMultiActionsSettings(multiActionsSettings: MultiActionsSettings): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ multiActionsSettings });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setVirtualCursorSettings(virtualCursorSettings: VirtualCursorSettings): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ virtualCursorSettings });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setPcWakeSettings(pcWakeSettings: PcWakeSettings): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ pcWakeSettings });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async setModsServerSettings(modsServerSettings: ModsServerSettings): Promise<BridgeSnapshot> {
    this.snapshot.settings = this.settingsStore.update({ modsServerSettings });
    this.emitSnapshot();
    return this.getSnapshot();
  }


  private async applyChordBindings(settings: CompanionSettings): Promise<void> {
    const activeAssignments = settings.chordAssignments.filter((assignment) => (
      isChordBindingAllowed(
        assignment.starter,
        assignment.button,
        settings.edgeProfileSwitchingBlocked
      )
    ));
    await this.sendCommand(COMMAND_ID.SET_CHORD_BINDINGS, activeAssignments.length, {
      throwOnCommandError: false,
      extraPayload: buildChordBindingsPayload(activeAssignments, settings.chordFunctions)
    });
  }

  private async runSettingAction(action: string, ...values: unknown[]): Promise<BridgeSnapshot> {
    const input = values.map((value) => value === Infinity ? '+Infinity' : value === -Infinity ? '-Infinity' : value);
    type SettingEffect =
      | { kind: 'command'; id: keyof typeof COMMAND_ID; value: number; payload?: number[] }
      | { kind: 'setting'; id: keyof typeof COMMAND_ID; value: number; patch: Partial<CompanionSettings>; payload?: number[] }
      | { kind: 'save'; patch: Partial<CompanionSettings> }
      | { kind: 'status'; patch: Partial<BridgeStatusPayload>; emit: boolean }
      | { kind: 'firmwareSpeakerVolume'; value: number }
      | { kind: 'hostPersonaTransition'; mode: HostPersonaMode; previousMode: HostPersonaMode }
      | { kind: 'emit' | 'audioHapticsIfConnected' | 'audioEngine' | 'resetTriggersIfConnected'
          | 'feedbackIfConnected' | 'micKeepalive' | 'stopMicKeepalive' | 'readAudioStatus'
          | 'lightbarIfConnected' | 'updatePowerSaving' | 'chordsUnblocked' | 'chords'
          | 'chordsIfConnected' | 'touchpadIfConnected' | 'turboIfConnected' | 'restoreDefaults' | 'readDefaultRender' };
    const request = {
      action, input,
      settings: this.settingsStore.get(),
      headset: Boolean(this.audioStatus?.headsetPlugged),
      passthrough: this.systemAudioHapticsPassthroughActive,
      audioSupported: this.audioReactiveHapticsSupported(),
      hostPersonaMode: this.snapshot.status?.hostPersonaMode ?? this.snapshot.settings.hostPersonaMode,
      connected: this.snapshot.state === 'connected'
    };
    let shouldRestoreDefaultRender = false;
    const callback = workflowCallback(async (_operation, payload) => {
      const step = payload as SettingEffect;
      switch (step.kind) {
        case 'command':
          await this.sendCommand(COMMAND_ID[step.id], step.value, {
            expectSettingsRevisionChange: true, extraPayload: step.payload
          });
          break;
        case 'setting':
          await this.sendSettingCommand(COMMAND_ID[step.id], step.value, step.patch, step.payload);
          break;
        case 'readDefaultRender':
          shouldRestoreDefaultRender = await this.defaultRenderIsBridgeEndpoint();
          break;
        case 'hostPersonaTransition':
          if (shouldRestoreDefaultRender) {
            this.queueHostPersonaDefaultRenderRestore(step.mode);
          } else {
            this.hostPersonaDefaultRenderRestore = null;
          }
          this.beginHostPersonaTransition(step.mode, step.previousMode);
          this.resetSystemAudioHapticsRecovery();
          void this.systemAudioHapticsEngine.stop().catch((error) => {
            const message = error instanceof Error ? error.message : String(error);
            this.appendAudioDebugLines([`[SystemHaptics] persona switch stop failed: ${message}`]);
          });
          this.applyHostPersonaTransitionSnapshot(this.snapshot.diagnostics.rawDevices);
          break;
        case 'save':
          this.snapshot.settings = this.settingsStore.update(step.patch);
          break;
        case 'status':
          if (this.snapshot.status) {
            Object.assign(this.snapshot.status, step.patch);
            if (step.emit) this.emitSnapshot();
          }
          break;
        case 'emit':
          this.emitSnapshot();
          break;
        case 'audioHapticsIfConnected':
          if (this.snapshot.state === 'connected') await this.applyAudioReactiveHapticsSettings(this.snapshot.settings, true);
          break;
        case 'audioEngine':
          await this.updateSystemAudioHapticsEngine();
          break;
        case 'resetTriggersIfConnected':
          if (this.snapshot.state === 'connected') {
            await this.sendCommand(COMMAND_ID.RESET_ADAPTIVE_TRIGGERS, 0, { throwOnCommandError: false });
          }
          break;
        case 'feedbackIfConnected':
          if (this.snapshot.state === 'connected') await this.runFirmwarePlan('feedback', this.snapshot.settings, true);
          break;
        case 'firmwareSpeakerVolume':
          await this.setFirmwareSpeakerVolume(step.value, true);
          break;
        case 'micKeepalive':
          await this.updateMicKeepaliveEngine(Boolean(this.snapshot.status?.controllerConnected));
          break;
        case 'stopMicKeepalive':
          await this.micKeepaliveEngine.stop();
          break;
        case 'readAudioStatus':
          await this.readAudioStatus();
          break;
        case 'lightbarIfConnected':
          if (this.snapshot.state === 'connected') {
            await this.applyLightbarSettings(this.snapshot.settings, true, false);
            await this.applyLightbarBatteryMode(this.snapshot.settings, true);
          }
          break;
        case 'updatePowerSaving':
          if (this.snapshot.state === 'connected') {
            const previous = this.controllerPowerSavingActive;
            this.controllerPowerSavingActive = this.isControllerPowerSavingActive(this.snapshot.settings);
            if (previous !== this.controllerPowerSavingActive) {
              await this.applyControllerPowerSavingSensitiveSettings(this.snapshot.settings, true);
            }
          }
          break;
        case 'chordsUnblocked':
          await this.applyChordBindings({ ...this.snapshot.settings, edgeProfileSwitchingBlocked: false });
          break;
        case 'chords':
          await this.applyChordBindings(this.snapshot.settings);
          break;
        case 'chordsIfConnected':
          if (this.snapshot.state === 'connected') await this.applyChordBindings(this.snapshot.settings);
          break;
        case 'touchpadIfConnected':
          if (this.snapshot.state === 'connected') await this.applyTouchpadZoneSettings(this.snapshot.settings, true);
          break;
        case 'turboIfConnected':
          if (this.snapshot.state === 'connected') await this.applyTurboSettings(this.snapshot.settings, true);
          break;
        case 'restoreDefaults':
          this.snapshot.settings = this.settingsStore.restoreDefaults();
          break;
      }
    }, () => true);
    await this.polling.runBridgePlan(callback, JSON.stringify(request));
    return this.getSnapshot();
  }

  private async sendSettingCommand(
    commandId: number,
    value: number,
    settingUpdate: Partial<CompanionSettings>,
    extraPayload?: ArrayLike<number>
  ): Promise<void> {
    const ack = await this.sendCommand(commandId, value, {
      expectSettingsRevisionChange: true,
      ...(extraPayload ? { extraPayload } : {})
    });
    if (ack.resultCode === ACK_RESULT.OK) {
      this.snapshot.settings = this.settingsStore.update(settingUpdate);
      this.emitSnapshot();
    }
  }

  private async enqueueBridgeEffect<T>(
    queue: 'command' | 'shortcut',
    operation: () => Promise<T>
  ): Promise<T> {
    let outcome: { value: T } | { error: unknown } | undefined;
    await this.polling.enqueueEffect(queue, workflowCallback(async () => {
      try {
        outcome = { value: await operation() };
      } catch (error) {
        outcome = { error };
      }
    }, () => false));
    if (!outcome) throw new Error('The bridge effect did not complete.');
    if ('error' in outcome) throw outcome.error;
    return outcome.value;
  }

  private acceptCommandTransportLoss(
    commandId: number,
    sequence: number,
    previousSettingsRevision: number | null
  ): BridgeAckPayload {
    const ack = {
      commandId: commandId & 0xff,
      commandSequence: sequence,
      resultCode: ACK_RESULT.OK,
      detailCode: 0,
      settingsRevision: previousSettingsRevision ?? 0,
      uptimeSeconds: this.snapshot.diagnostics.uptimeSeconds ?? 0,
      protocolVersion: this.snapshot.diagnostics.protocolVersion ?? 'unknown'
    };
    this.snapshot.diagnostics.lastAck = ack;
    this.snapshot.diagnostics.lastError = null;
    this.emitSnapshot();
    this.closeDevice();
    return ack;
  }

  private async sendCommand(commandId: number, value: number, options: CommandOptions = {}) {
    return this.enqueueBridgeEffect('command', async () => {
      if (this.stopping) throw new Error('No companion bridge is connected.');
      if (options.expectedTransport) {
        if (this.device !== options.expectedTransport) throw new Error('No companion bridge is connected.');
      } else {
        await this.ensureCompanionDevice(options.allowProtocolMismatch ? { allowProtocolMismatch: true } : undefined);
      }
      if (!this.device) {
        throw new Error('No companion bridge is connected.');
      }

      const sequence = this.polling.nextCommandSequence();
      const protocolMinor = this.commandProtocolMinorFor(options);
      const previousSettingsRevision = this.snapshot.diagnostics.settingsRevision;
      let ack: BridgeAckPayload;
      try {
        ack = await this.device.executeCommand(commandId, sequence, value, options.extraPayload, {
          protocolMinor,
          currentOrOlder: options.allowProtocolMismatch,
          deferredAckTimeoutMs: options.deferredAckTimeoutMs
        });
      } catch (error) {
        if (!options.allowAckTransportLoss || !isBridgeTransportError(error)) {
          throw error;
        }
        return this.acceptCommandTransportLoss(commandId, sequence, previousSettingsRevision);
      }
      const decision = invokeBridgeCore<AckDecision>('orchestration.ack', {
        ack, commandId, sequence,
        previousRevision: previousSettingsRevision,
        expectRevision: options.expectSettingsRevisionChange
      });
      this.snapshot.diagnostics.lastAck = ack;
      if (decision.state === 'stale') {
        this.snapshot.diagnostics.lastError = decision.message;
        this.emitSnapshot();
        throw new Error(decision.message);
      }
      this.snapshot.diagnostics.settingsRevision = ack.settingsRevision;
      this.snapshot.diagnostics.lastError = decision.state === 'rejected' ? decision.message : null;
      this.emitSnapshot();

      if (decision.state === 'rejected' && options.throwOnCommandError !== false) {
        throw new Error(decision.message);
      }
      if (decision.state === 'unchanged') {
        this.snapshot.diagnostics.lastError = decision.message;
        this.emitSnapshot();
        throw new Error(decision.message);
      }
      return ack;
    });
  }

  private async updateSystemAudioHapticsEngine(): Promise<void> {
    const settings = this.settingsStore.get();
    const action = invokeBridgeCore<'test' | 'disable' | 'backoff' | 'start'>('audio.action', {
      ...this.audioRecoveryStatus(settings),
      operation: 'update',
      testing: this.hapticsTestActive,
      supported: this.systemAudioHapticsSupported()
    });
    if (action !== 'start') {
      if (action === 'disable') {
        const wasPassthroughActive = this.systemAudioHapticsPassthroughActive;
        this.systemAudioHapticsPassthroughActive = false;
        this.resetSystemAudioHapticsRecovery();
        await this.systemAudioHapticsEngine.stop();
        if (wasPassthroughActive && this.device && this.audioReactiveHapticsSupported()) {
          await this.applyAudioReactiveHapticsSettings(settings, false);
        }
      } else {
        await this.systemAudioHapticsEngine.stop();
      }
      return;
    }

    try {
      const wasRunning = this.systemAudioHapticsEngine.isActive();
      await this.systemAudioHapticsEngine.start(this.systemAudioHapticsConfig(settings), this.currentHostPersonaMode());
      if (this.systemAudioHapticsPassthroughActive) {
        this.systemAudioHapticsPassthroughActive = false;
        await this.applyAudioReactiveHapticsSettings(settings, false);
      }
      this.systemAudioHapticsRetryAt = 0;
      this.systemAudioHapticsWaitingForApp = false;
      this.systemAudioHapticsExitedAppProcessId = null;
      if (!wasRunning) {
        this.systemAudioHapticsRunningSince = Date.now();
      }
    } catch (error) {
      await this.systemAudioHapticsEngine.stop();
      if ((error as { reason?: unknown } | null)?.reason === 'app-session-unavailable') {
        // A closed game returns under a new process. Watch the session list for
        // it every second rather than relaunching the helper on a backoff.
        if (!this.systemAudioHapticsWaitingForApp) {
          this.appendAudioDebugLines(['[SystemHaptics] waiting for the selected app to play audio']);
        }
        this.systemAudioHapticsWaitingForApp = true;
        this.systemAudioHapticsRunningSince = null;
        this.systemAudioHapticsRetryAt = Date.now() + SYSTEM_AUDIO_HAPTICS_APP_CHECK_MS;
        return;
      }
      if (this.systemAudioHapticsPassthroughActive) {
        this.systemAudioHapticsRetryAt = Date.now() + SYSTEM_AUDIO_HAPTICS_BYPASS_RETRY_MS;
        await this.applyAudioReactiveHapticsSettings(settings, false);
        this.appendAudioDebugLines([
          `[SystemHaptics] mirror bypassed because Windows output is already DS5 Bridge; firmware passthrough active retryInMs=${SYSTEM_AUDIO_HAPTICS_BYPASS_RETRY_MS}`
        ]);
        return;
      }
      const retryInMs = this.scheduleSystemAudioHapticsRetry();
      const message = error instanceof Error ? error.message : String(error);
      this.appendAudioDebugLines([
        `[SystemHaptics] capture unavailable retryInMs=${retryInMs} error=${message}`
      ]);
    }
  }

  // A helper that starts and then exits shortly afterwards (for example a
  // device that keeps failing) used to be relaunched on every status poll,
  // recreating the Windows audio session and flashing the volume mixer.
  // Back off exponentially up to 30 s; a stable run resets the backoff.
  private scheduleSystemAudioHapticsRetry(): number {
    this.systemAudioHapticsRunningSince = null;
    const retry = invokeBridgeCore<{ delay: number; failures: number; retryAt: number }>('audio.retry', {
      now: Date.now(),
      failures: this.systemAudioHapticsFailures,
      baseMs: SYSTEM_AUDIO_HAPTICS_RETRY_MS,
      maxMs: SYSTEM_AUDIO_HAPTICS_MAX_RETRY_MS
    });
    this.systemAudioHapticsFailures = retry.failures;
    this.systemAudioHapticsRetryAt = retry.retryAt;
    return retry.delay;
  }

  private noteSystemAudioHapticsHelperExited(): void {
    const action = invokeBridgeCore<'ignore' | 'reset' | 'retry'>('audio.exit', {
      started: this.systemAudioHapticsRunningSince,
      now: Date.now(),
      stableMs: SYSTEM_AUDIO_HAPTICS_STABLE_MS
    });
    this.systemAudioHapticsRunningSince = null;
    if (action === 'ignore') return;
    if (action === 'reset') {
      this.systemAudioHapticsFailures = 0;
      return;
    }
    const retryInMs = this.scheduleSystemAudioHapticsRetry();
    this.appendAudioDebugLines([
      `[SystemHaptics] helper exited soon after starting retryInMs=${retryInMs}`
    ]);
  }

  // Route, persona, settings and connection changes start a fresh recovery.
  private resetSystemAudioHapticsRecovery(): void {
    this.systemAudioHapticsRetryAt = 0;
    this.systemAudioHapticsFailures = 0;
    this.systemAudioHapticsRunningSince = null;
    this.systemAudioHapticsWaitingForApp = false;
    this.systemAudioHapticsExitedAppProcessId = null;
  }

  // Matches the way the helper resolves the app: a saved path is
  // authoritative, then the executable name, then the saved process id. The
  // process that just exited may linger in the list and never counts.
  private async selectedAudioHapticsAppAvailable(): Promise<boolean> {
    const source = this.settingsStore.get().audioReactiveHapticsSource;
    if (typeof source !== 'object' || source === null || source.kind !== 'app-session') {
      return true;
    }
    return invokeBridgeCore<boolean>('audio.available', {
      source,
      sessions: await this.listAudioHapticsSessions(),
      exitedPid: this.systemAudioHapticsExitedAppProcessId
    });
  }

  private async handleSystemAudioHapticsStatus(line: string): Promise<void> {
    if (!line) {
      return;
    }

    try {
      const settings = this.settingsStore.get();
      const event = invokeBridgeCore<{
        kind: 'exit' | 'route' | 'enable-passthrough' | 'disable-passthrough' | 'ignore';
        exitedPid?: number | null;
      }>('audio.event', {
        line,
        desired: this.systemAudioHapticsDesired(settings),
        passthrough: this.systemAudioHapticsPassthroughActive
      });
      switch (event.kind) {
        case 'exit':
          this.noteSystemAudioHapticsHelperExited();
          break;
        case 'route':
          this.resetSystemAudioHapticsRecovery();
          this.systemAudioHapticsExitedAppProcessId = event.exitedPid ?? null;
          await this.systemAudioHapticsEngine.stop();
          await this.updateSystemAudioHapticsEngine();
          break;
        case 'enable-passthrough':
        case 'disable-passthrough':
          this.systemAudioHapticsPassthroughActive = event.kind === 'enable-passthrough';
          if (this.device && this.audioReactiveHapticsSupported()) {
            await this.applyAudioReactiveHapticsSettings(settings, false);
          }
          this.emitSnapshot();
          break;
        case 'ignore':
          break;
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.appendAudioDebugLines([`[SystemHaptics] status handling failed: ${message}`]);
    }
  }

  private async updateMicKeepaliveEngine(controllerConnected: boolean): Promise<void> {
    try {
      const settings = this.settingsStore.get();
      if (
        !MIC_KEEPALIVE_ENABLED
        || !controllerConnected
        || !settings.duplexMicEnabled
        || settings.micMuted
      ) {
        await this.micKeepaliveEngine.stop();
        return;
      }
      await this.micKeepaliveEngine.start();
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.appendAudioDebugLines([`[MicKeepalive] error: ${message}`]);
    }
  }

  // Relaunches a helper that exited or failed to start once its backoff has
  // elapsed. Settings reapply starts it for a new connection, and a persona
  // switch in progress restarts it when the switch completes.
  private audioRecoveryStatus(settings: CompanionSettings) {
    return {
      now: Date.now(),
      retryAt: this.systemAudioHapticsRetryAt,
      desired: this.systemAudioHapticsDesired(settings),
      attached: this.device !== null,
      controllerReady: this.controllerAudioReady()
    };
  }

  private async recoverSystemAudioHapticsIfDue(): Promise<void> {
    const due = invokeBridgeCore<boolean>('audio.action', {
      ...this.audioRecoveryStatus(this.settingsStore.get()),
      operation: 'recover',
      active: this.systemAudioHapticsEngine.isActive(),
      reapplying: this.reapplyActive,
      appliedSession: this.polling.appliedSessionKey(),
      session: this.polling.sessionKey(),
      transitioning: this.hostPersonaTransition !== null && this.hostPersonaTransition.completedAt === null
    });
    if (!due) return;
    if (this.systemAudioHapticsWaitingForApp && !await this.selectedAudioHapticsAppAvailable()) {
      this.systemAudioHapticsRetryAt = Date.now() + SYSTEM_AUDIO_HAPTICS_APP_CHECK_MS;
      return;
    }
    await this.updateSystemAudioHapticsEngine();
  }

  private async poll(): Promise<void> {
    if (this.stopping) return;
    let rawDevices: HidDeviceSummary[] = [];
    let status: BridgeStatusPayload | null = null;
    let deviceIdentity: CompanionDeviceIdentityPayload | null = null;
    let transition: HostPersonaTransition | null = null;
    let completedPersona: HostPersonaMode | null = null;
    let settings: CompanionSettings;
    const current = () => {
      if (!status) throw new Error('Bridge status is unavailable.');
      return status;
    };

    const effects: Record<string, (input: unknown) => unknown> = {
      'census-state': () => ({
        now: Date.now(),
        lastAt: this.lastBridgeCensusAt,
        interval: this.bridgeCensusSource.isResident() ? BRIDGE_CENSUS_INTERVAL_MS : ONE_SHOT_BRIDGE_CENSUS_INTERVAL_MS
      }),
      'refresh-census': () => this.refreshBridgeCensus(),
      discover: async () => { rawDevices = await this.refreshUnavailableDevices(); },
      'read-status': async () => {
        try {
          status = await this.openAndReadStatus();
          return { status };
        } catch (error) {
          if (!(error instanceof ProtocolError)) throw error;
          return { protocolError: error.message };
        }
      },
      'publish-protocol-error': (message) => this.publishIncompatiblePoll(rawDevices, null, String(message)),
      'close-device': () => this.closeDevice(),
      'publish-missing': () => {
        this.markBridgeUnavailableAfterDisconnect(rawDevices, this.normalFirmwarePresent(rawDevices));
        this.emitSnapshot();
      },
      'probe-identity': () => this.verifyBridgeIdentityProbe(rawDevices),
      'take-attach-census': () => {
        if (!this.openedDeviceCensusCheckPending) return null;
        this.openedDeviceCensusCheckPending = false;
        return { path: this.devicePath, listed: Boolean(this.devicePath && this.bridgeCensusHasPath(this.devicePath)) };
      },
      'publish-old-firmware': (message) => this.publishIncompatiblePoll(rawDevices, current(), String(message)),
      'advance-persona': (now) => {
        transition = this.advanceHostPersonaTransition(current(), Number(now));
        completedPersona = this.consumeCompletedHostPersonaMode();
        return {
          transitioning: transition !== null,
          completed: completedPersona,
          notify: this.settingsStore.get().notifyPersonaChange
        };
      },
      'notify-persona': (persona) => this.emit('toast', {
        title: 'DS5 Bridge',
        body: `Switched to ${hostPersonaModeLabel(persona as HostPersonaMode)} mode`
      } satisfies BridgeToast),
      'stop-controller-audio': () => this.stopControllerAudioPolling(),
      'trigger-trace': () => this.readTriggerTraceThrottled(),
      'feedback-trace': () => this.readFeedbackTraceThrottled(),
      'firmware-log': () => this.readFirmwareLog(),
      'audio-debug': () => this.readAudioDebugThrottled(true),
      'audio-status': () => this.readAudioStatus(),
      'device-identity': async () => { deviceIdentity = await this.readDeviceIdentity(); },
      'update-identity-and-notify': () => {
        this.updateConnectedDeviceIdentity(deviceIdentity, current().controllerConnected);
        this.maybeEmitStatusToasts(current());
      },
      now: () => Date.now(),
      'device-path': () => this.devicePath,
      'read-reset-evidence': async () => { this.resetEvidence = await this.readResetEvidence(); },
      'prepare-settings': () => {
        settings = this.applyBoundControllerProfile();
        return { duplex: settings.duplexMicEnabled, micMuted: settings.micMuted };
      },
      'sync-mute': (muted) => {
        settings = this.settingsStore.update(customSettingUpdate({ micMuted: muted === true }));
      },
      'publish-connected': (update) => this.publishConnectedPoll(
        rawDevices, current(), settings, deviceIdentity, transition, update as BridgeDiagnostics['firmwareUpdateAvailable']
      ),
      'schedule-rediscovery': () => this.scheduleHostPersonaTransitionPoll(),
      'restore-render': () => this.restoreHostPersonaDefaultRenderIfReady(current()),
      'restart-audio': () => this.restartSystemAudioHapticsAfterPersonaTransition(completedPersona!),
      'recover-audio': () => this.recoverSystemAudioHapticsIfDue(),
      'mic-keepalive': () => this.updateMicKeepaliveEngine(current().controllerConnected),
      'power-saving': () => this.syncControllerPowerSavingState(settings),
      reapply: () => this.queueStartupReapply(),
      'speaker-ahead': () => this.sendSpeakerSettingsAhead(settings),
      shortcuts: () => this.pollShortcutEvent()
    };
    await this.polling.pollOnce(workflowCallback((operation, input) => {
      if (!Object.hasOwn(effects, operation)) throw new Error(`Unknown status effect: ${operation}`);
      return effects[operation](input);
    }, () => true), JSON.stringify({
      now: Date.now(),
      minimumFirmware: MIN_SUPPORTED_FIRMWARE_VERSION,
      bundledFirmware: BUNDLED_FIRMWARE_VERSION
    }));
  }

  private publishIncompatiblePoll(
    rawDevices: HidDeviceSummary[], status: BridgeStatusPayload | null, message: string
  ): void {
    this.noteControllerUnavailableForToasts();
    this.snapshot = {
      state: 'incompatible',
      message: FIRMWARE_UPDATE_REQUIRED_MESSAGE,
      status,
      settings: this.settingsStore.get(),
      diagnostics: this.withAudioDebugDiagnostics({
        ...emptyDiagnostics(rawDevices),
        hidPath: this.devicePath,
        ...(status && {
          protocolVersion: status.protocolVersion,
          uptimeSeconds: status.uptimeSeconds,
          settingsRevision: status.settingsRevision,
          lastAck: this.snapshot.diagnostics.lastAck
        }),
        lastError: message,
        lastPollAt: Date.now()
      })
    };
    this.emitSnapshot();
  }

  private publishConnectedPoll(
    rawDevices: HidDeviceSummary[],
    status: BridgeStatusPayload,
    settings: CompanionSettings,
    deviceIdentity: CompanionDeviceIdentityPayload | null,
    transition: HostPersonaTransition | null,
    update: BridgeDiagnostics['firmwareUpdateAvailable']
  ): void {
    this.snapshot = {
      state: transition ? 'transitioning' : 'connected',
      message: transition ? this.hostPersonaTransitionMessage(transition) : 'Companion firmware connected',
      status,
      settings: {
        ...settings,
        idleDisconnectTimeoutMinutes: status.idleDisconnectTimeoutMinutes
      },
      diagnostics: this.withAudioDebugDiagnostics({
        hidPath: this.devicePath,
        protocolVersion: status.protocolVersion,
        uptimeSeconds: status.uptimeSeconds,
        settingsRevision: status.settingsRevision,
        lastAck: this.snapshot.diagnostics.lastAck,
        lastError: null,
        firmwareUpdateAvailable: update,
        lastPollAt: Date.now(),
        rawDevices,
        deviceIdentity,
        resetEvidence: this.resetEvidence
      }),
      personaTransition: transition
    };
    this.emitSnapshot();
  }

  private commandProtocolMinorFor(options: CommandOptions): number | undefined {
    if (!options.allowProtocolMismatch) {
      return undefined;
    }
    const version = this.incompatibleCompanionProtocolVersion;
    return version?.major === PROTOCOL_MAJOR && version.minor <= PROTOCOL_MINOR
      ? version.minor
      : undefined;
  }

  private async ensureCompanionDevice(options: { allowProtocolMismatch?: boolean } = {}): Promise<void> {
    if (this.device) {
      return;
    }
    try {
      await this.openAndReadStatus();
    } catch (error) {
      if (options.allowProtocolMismatch && isProtocolMismatch(error) && this.device) {
        return;
      }
      throw error;
    }
  }

  private async openAndReadStatus(): Promise<BridgeStatusPayload | null> {
    let selectedPath: string | undefined;
    let protocolError: ProtocolError | undefined;
    let status: BridgeStatusPayload | null = null;
    const effects: Record<string, (input: unknown) => unknown> = {
      'transport-state': () => ({
        stopping: this.stopping,
        attached: Boolean(this.device),
        transitioning: this.isHostPersonaTransitionActive(),
        now: Date.now(),
        lastCensus: this.lastBridgeCensusAt,
        resident: this.bridgeCensusSource.isResident(),
        retryMs: HOST_PERSONA_TRANSITION_OPEN_RETRY_MS
      }),
      'refresh-census': () => this.refreshBridgeCensus(),
      'select-path': () => {
        const path = this.preferredBridgePathForOpen();
        if (path === null) return false;
        selectedPath = path;
        return true;
      },
      open: async (retryTimeoutMs) => {
        if (this.stopping) throw new Error('No companion bridge is connected.');
        const device = await WinUsbCompanionTransport.open({
          retryTimeoutMs: Number(retryTimeoutMs), devicePath: selectedPath
        });
        if (this.stopping) {
          device.close();
          throw new Error('No companion bridge is connected.');
        }
        this.attachTransport(device);
      },
      close: () => this.closeDevice(),
      read: async () => {
        const device = this.device;
        if (!device) return;
        try {
          const value = await device.readStatus();
          if (this.device === device) {
            status = value;
            this.incompatibleCompanionProtocolVersion = null;
          }
        } catch (error) {
          if (this.device !== device) return;
          if (!(error instanceof ProtocolError)) throw error;
          protocolError = error;
          if (isProtocolMismatch(error)) {
            this.incompatibleCompanionProtocolVersion =
              (error as ProtocolError & { reportProtocolVersion?: ReportProtocolVersion }).reportProtocolVersion ?? null;
          }
        }
      }
    };
    await this.polling.readBridgeStatus(workflowCallback((operation, input) => {
      if (!Object.hasOwn(effects, operation)) throw new Error(`Unknown transport effect: ${operation}`);
      return effects[operation](input);
    }, () => true));
    if (protocolError) throw protocolError;
    return status;
  }

  private attachTransport(device: WinUsbCompanionTransport): void {
    this.device = device;
    this.deviceOpenGeneration += 1;
    device.on('error', (error: Error) => this.publishError(error));
    device.on('close', () => { void this.handleCompanionTransportClose(device); });
    this.devicePath = device.path;
    this.openedDeviceCensusCheckPending = true;
    this.syncAudioHelperBridgeTarget();
    this.polling.shortcutReadCompleted();
    this.polling.resetSession(false);
  }

  private async handleCompanionTransportClose(closedDevice: WinUsbCompanionTransport): Promise<void> {
    if (this.device !== closedDevice) {
      return;
    }
    this.closeDevice();
    let rawDevices: HidDeviceSummary[] = [];
    try {
      rawDevices = await this.refreshUnavailableDevices(true);
    } catch (error) {
      this.publishError(error);
    }
    this.markBridgeUnavailableAfterDisconnect(rawDevices, this.normalFirmwarePresent(rawDevices));
    this.emitSnapshot();
  }

  private maybeEmitStatusToasts(status: BridgeStatusPayload): void {
    this.dispatchStatusNotifications(status);
  }

  private noteControllerUnavailableForToasts(): void {
    this.dispatchStatusNotifications(null);
  }

  private dispatchStatusNotifications(status: BridgeStatusPayload | null): void {
    const settings = this.settingsStore.get();
    const next = invokeBridgeCore<{
      connected: boolean; deadline: number | null; low: boolean; messages: string[];
    }>('orchestration.statusNotifications', {
      previous: this.previousControllerConnected,
      deadline: this.connectToastDeadline,
      wasLow: this.lowBatteryToastActive,
      unavailable: status === null,
      connected: status?.controllerConnected,
      battery: status?.batteryPercent,
      power: status?.rawPowerState,
      notifyConnection: settings.notifyControllerConnection,
      notifyLow: settings.notifyLowBattery,
      now: Date.now(),
      batteryWaitMs: CONNECT_TOAST_BATTERY_WAIT_MS,
      lowThreshold: LOW_BATTERY_PERCENT
    });
    this.previousControllerConnected = next.connected;
    this.connectToastDeadline = next.deadline;
    this.lowBatteryToastActive = next.low;
    for (const body of next.messages) {
      this.emit('toast', { title: 'DS5 Bridge', body } satisfies BridgeToast);
    }
  }

  private async reapplySettingsUntilSettled(): Promise<void> {
    const task = JSON.parse(this.polling.beginReapply(Date.now())) as
      { generation: number; expectRevision: boolean } | null;
    if (!task) return;
    try {
      await this.runFirmwarePlan('apply', this.settingsStore.get(), task.expectRevision, {
        reapplyGeneration: task.generation
      });
    } catch (error) {
      if (this.polling.finishReapply(task.generation, false, Date.now())) this.publishError(error);
      return;
    }
    if (this.polling.finishReapply(task.generation, true, Date.now())) {
      await this.updateSystemAudioHapticsEngine();
    }
  }

  private queueStartupReapply(): void {
    if (this.stopping || this.reapplyWork) return;
    this.reapplyWork = this.reapplySettingsUntilSettled()
      .catch((error) => this.publishError(error))
      .finally(() => { this.reapplyWork = null; });
  }

  private get reapplyActive(): boolean {
    return this.polling.reapplyActive();
  }

  // Send speaker settings while waiting for the controller, before USB reattaches.
  private async sendSpeakerSettingsAhead(settings: CompanionSettings): Promise<void> {
    const generation = this.polling.beginSpeakerPreload();
    if (generation == null) return;
    try {
      await this.applySpeakerSettings(settings, false);
      this.polling.speakerPreloaded(generation);
    } catch {
      // The next status poll may retry, or the full reapply will follow on connect.
    }
  }

  private async applyCurrentSettings(settings: CompanionSettings, expectSettingsRevisionChange: boolean): Promise<void> {
    await this.runFirmwarePlan('apply', settings, expectSettingsRevisionChange);
  }

  private async runFirmwarePlan(
    plan: FirmwarePlan,
    settings: CompanionSettings,
    expectSettingsRevisionChange: boolean,
    parameters?: { brightness: number; refresh: boolean } | { reapplyGeneration: number }
  ): Promise<void> {
    const callback = workflowCallback(async (_operation, payload) => {
      const step = payload as FirmwarePlanStep;
      switch (step.type) {
        case 'command':
          await this.sendCommand(COMMAND_ID[step.id], step.value, {
            ...(step.skipRevision ? {} : { expectSettingsRevisionChange }),
            ...(step.payload ? { extraPayload: step.payload } : {}),
            ...(step.ignoreResult ? { throwOnCommandError: false } : {})
          });
          break;
        case 'lightbar':
          await this.applyLightbarSettings(settings, expectSettingsRevisionChange);
          break;
        case 'battery-mode':
          await this.applyLightbarBatteryMode(settings, expectSettingsRevisionChange);
          break;
        case 'haptics-gain':
          await this.sendCommand(COMMAND_ID.SET_HAPTICS_GAIN, this.effectiveHapticsGain(settings), { expectSettingsRevisionChange });
          break;
        case 'classic-rumble-gain':
          await this.sendCommand(COMMAND_ID.SET_CLASSIC_RUMBLE_GAIN, this.effectiveClassicRumbleGain(settings), { expectSettingsRevisionChange });
          break;
        case 'trigger-intensity':
          await this.sendCommand(COMMAND_ID.SET_TRIGGER_EFFECT_INTENSITY, this.effectiveTriggerEffectIntensity(settings), { expectSettingsRevisionChange });
          break;
        case 'audio-haptics':
          await this.applyAudioReactiveHapticsSettings(settings, expectSettingsRevisionChange);
          break;
        case 'audio-engine':
          await this.updateSystemAudioHapticsEngine();
          break;
        case 'speaker':
          await this.applySpeakerSettings(settings, expectSettingsRevisionChange);
          break;
        case 'speaker-volume':
          await this.setFirmwareSpeakerVolume(step.value, expectSettingsRevisionChange);
          break;
        case 'remap':
          await this.applyButtonRemapping(settings, expectSettingsRevisionChange);
          break;
        case 'touchpad':
          await this.applyTouchpadZoneSettings(settings, expectSettingsRevisionChange);
          break;
        case 'turbo':
          await this.applyTurboSettings(settings, expectSettingsRevisionChange);
          break;
        case 'chords':
          await this.applyChordBindings(settings);
          break;
      }
    }, () => true);
    await this.polling.runBridgePlan(callback, JSON.stringify({ plan, settings, ...parameters }));
  }

  // Keep a game's current lightbar color when settings are reapplied.
  private async applyLightbarSettings(
    settings: CompanionSettings,
    expectSettingsRevisionChange: boolean,
    refresh = true
  ): Promise<void> {
    await this.runFirmwarePlan('lightbar', settings, expectSettingsRevisionChange, {
      brightness: this.effectiveLightbarBrightness(settings),
      refresh
    });
  }

  private async applyLightbarBatteryMode(
    settings: CompanionSettings,
    expectSettingsRevisionChange: boolean
  ): Promise<void> {
    await this.sendCommand(COMMAND_ID.SET_LIGHTBAR_BATTERY_MODE, this.effectiveLightbarBatteryMode(settings), {
      expectSettingsRevisionChange
    });
  }

  private async applySpeakerSettings(settings: CompanionSettings, expectSettingsRevisionChange: boolean): Promise<void> {
    await this.runFirmwarePlan('speaker', settings, expectSettingsRevisionChange);
  }

  private async setFirmwareSpeakerVolume(percent: number, expectSettingsRevisionChange: boolean): Promise<void> {
    const value = Math.max(0, Math.min(100, Math.round(percent)));
    await this.sendCommand(COMMAND_ID.SET_SPEAKER_VOLUME, value, {
      expectSettingsRevisionChange
    });
    if (this.snapshot.status) {
      this.snapshot.status.speakerVolumePercent = value;
    }
  }

  private publishError(error: unknown): void {
    const message = error instanceof Error ? error.message : String(error);
    if (this.applyHostPersonaTransitionSnapshot(this.snapshot.diagnostics.rawDevices)) {
      this.appendAudioDebugLines([`[HostBridge] masked persona transition error: ${message}`]);
      this.emitSnapshot();
      return;
    }

    const isIncompatible = error instanceof ProtocolError && error.code === 'bad-version';
    this.snapshot = {
      ...this.snapshot,
      state: isIncompatible ? 'incompatible' : this.snapshot.state === 'no-bridge' ? 'no-bridge' : 'error',
      message: isIncompatible ? FIRMWARE_UPDATE_REQUIRED_MESSAGE : message,
      diagnostics: {
        ...this.snapshot.diagnostics,
        lastError: message,
        firmwareUpdateAvailable: null,
        lastPollAt: Date.now()
      }
    };
    this.emitSnapshot();
  }

  private static bridgePathsEqual(a: string | null | undefined, b: string | null | undefined): boolean {
    return Boolean(a && b && a.toLowerCase() === b.toLowerCase());
  }

  private async refreshBridgeCensus(): Promise<void> {
    this.lastBridgeCensusAt = Date.now();
    try {
      this.bridgeCensus = await this.bridgeCensusSource.list();
      // A bridge that attaches or leaves can change what an unnamed path is,
      // so earlier probe results no longer hold.
      const pathKey = this.bridgeCensus.bridges.map((bridge) => bridge.path.toLowerCase()).sort().join('\n');
      if (pathKey !== this.bridgeCensusPathKey) {
        this.bridgeCensusPathKey = pathKey;
        this.probedBridgePaths.clear();
      }
      this.followSelectedBridge();
    } catch {
      // Enumeration is supplementary; retain the last successful census.
    }
    this.recordBridgeIdentityAssociation();
    this.syncAudioHelperBridgeTarget();
  }

  private bridgeCensusHasPath(path: string): boolean {
    return Boolean(this.bridgeCensus?.bridges.some((bridge) => BridgeService.bridgePathsEqual(bridge.path, path)));
  }

  private connectionSelection(settings: CompanionSettings) {
    return {
      census: this.bridgeCensus?.bridges ?? [],
      identities: settings.bridgeIdentities,
      selectedPath: settings.selectedBridgePath,
      selectedUniqueId: settings.selectedBridgeUniqueId,
      activePath: this.device?.path ?? null,
      activeUniqueId: this.connectedBridgeUniqueId,
      probedPaths: [...this.probedBridgePaths]
    };
  }

  private followSelectedBridge(): void {
    const now = Date.now();
    const result = invokeBridgeCore<{ seen?: boolean; patch?: Partial<CompanionSettings> }>(
      'connection.follow',
      {
        ...this.connectionSelection(this.settingsStore.get()),
        transitionActive: this.isHostPersonaTransitionActive(),
        inGrace: now - this.selectedBridgeSeenAt < SELECTED_BRIDGE_REATTACH_GRACE_MS
      }
    );
    if (result.seen) this.selectedBridgeSeenAt = now;
    if (result.patch) this.snapshot.settings = this.settingsStore.update(result.patch);
  }

  private activeBridgePath(): string | null {
    return this.device?.path ?? this.settingsStore.get().selectedBridgePath ?? null;
  }

  /**
   * The path to open: the selected bridge's, found by its ID wherever the
   * census now lists it. A persona or controller the bridge has not had
   * before attaches it on a container no identity records, so when no listed
   * path carries the selected ID, each bridge the census cannot name is
   * opened in turn to read its ID, as Kitsune Input's remount identity probe
   * does, the saved path first. Null when the selected bridge is not plugged
   * in: a path the census no longer lists is not retried, and no other bridge
   * is opened in its place. Without a census (or with an empty one) the saved
   * path is tried as before.
   */
  private preferredBridgePathForOpen(): string | null | undefined {
    const switchingTo = this.hostPersonaTransition && this.hostPersonaTransition.completedAt === null
      ? this.hostPersonaTransition.to
      : null;
    const leavingUsbIds = switchingTo === null ? [] : Object.entries(HOST_PERSONA_USB_IDS)
      .filter(([persona]) => persona !== switchingTo).map(([, usbIds]) => usbIds);
    const result = invokeBridgeCore<{
      path: string | null;
      useDefault?: boolean;
      probe?: { path: string; expectedUniqueId: string };
    }>('connection.open', { ...this.connectionSelection(this.settingsStore.get()), leavingUsbIds });
    this.bridgeIdentityProbe = result.probe ?? null;
    return result.useDefault ? undefined : result.path;
  }

  /**
   * Checks that a bridge opened to look for the selected one is it, before
   * anything else is read from or sent to it. When it is, its path becomes the
   * selection's (unless bridge-only). Another bridge is recorded under its own
   * ID, so the list names it, and closed. The selection only moves to it once
   * the selected bridge has stayed away; see followSelectedBridge.
   */
  private async verifyBridgeIdentityProbe(rawDevices: HidDeviceSummary[]): Promise<boolean> {
    const probe = this.bridgeIdentityProbe;
    this.bridgeIdentityProbe = null;
    const devicePath = this.device?.path ?? null;
    if (!probe || !devicePath || !BridgeService.bridgePathsEqual(probe.path, devicePath)) {
      return true;
    }
    const reportedUniqueId = (await this.readDeviceIdentity())?.bridgeId?.toLowerCase() ?? null;
    if (reportedUniqueId === probe.expectedUniqueId) {
      this.selectedBridgeSeenAt = Date.now();
      if (!isBridgeOnlyPath(devicePath)) {
        this.snapshot.settings = this.settingsStore.update({ selectedBridgePath: devicePath });
      }
      return true;
    }
    if (reportedUniqueId) {
      this.recordBridgeContainer(reportedUniqueId, devicePath);
    }
    this.probedBridgePaths.add(devicePath.toLowerCase());
    this.closeDevice();
    this.markBridgeUnavailableAfterDisconnect(rawDevices, this.normalFirmwarePresent(rawDevices));
    this.emitSnapshot();
    return false;
  }

  /** A bridge's controller persona looks like a DualSense, so a listed bridge is never normal firmware. */
  private normalFirmwarePresent(rawDevices: HidDeviceSummary[]): boolean {
    return rawDevices.some(isDualSenseDevice) && !this.bridgeCensus?.bridges.length;
  }

  private syncAudioHelperBridgeTarget(): void {
    const devicePath = this.activeBridgePath();
    const containerId = devicePath
      ? this.bridgeCensus?.bridges.find((bridge) => (
          BridgeService.bridgePathsEqual(bridge.path, devicePath)
        ))?.containerId ?? undefined
      : undefined;
    setAudioHelperBridgeTarget({
      devicePath: devicePath ?? undefined,
      containerId: containerId ?? undefined
    });
  }

  private updateConnectedDeviceIdentity(
    identity: CompanionDeviceIdentityPayload | null,
    controllerConnected: boolean
  ): void {
    if (identity?.bridgeId) {
      this.connectedBridgeUniqueId = identity.bridgeId.toLowerCase();
      this.noteSelectedBridgeIdentity(this.connectedBridgeUniqueId);
    }
    if (!controllerConnected) {
      this.connectedControllerMac = null;
      this.bindingAppliedForMac = null;
    } else if (identity) {
      const nextControllerMac = identity.bluetoothAddress
        ? identity.bluetoothAddress.replaceAll(':', '').toLowerCase()
        : null;
      if (nextControllerMac !== this.connectedControllerMac) {
        this.connectedControllerMac = nextControllerMac;
        this.bindingAppliedForMac = null;
      }
    }
    this.recordBridgeIdentityAssociation();
  }

  /**
   * The connected bridge's firmware ID is authoritative for whose workspace
   * the live settings are. Runs before the profile binding and the settings
   * reapply, so a bridge is only ever sent its own settings. With no bridge
   * selected yet, the connected one becomes the selection.
   */
  private noteSelectedBridgeIdentity(uniqueId: string): void {
    const devicePath = this.device?.path;
    if (!devicePath || isBridgeOnlyPath(devicePath)) {
      return;
    }
    const settings = this.settingsStore.get();
    const selectedPath = settings.selectedBridgePath;
    if (selectedPath && !BridgeService.bridgePathsEqual(selectedPath, devicePath)) {
      return;
    }
    if (selectedPath && settings.selectedBridgeUniqueId === uniqueId) {
      return;
    }
    this.snapshot.settings = this.settingsStore.update({
      selectedBridgePath: selectedPath ?? devicePath,
      selectedBridgeUniqueId: uniqueId
    });
  }

  private applyBoundControllerProfile(): CompanionSettings {
    const settings = this.settingsStore.get();
    const binding = invokeBridgeCore<{ appliedFor: string; profile: string | null } | null>('profiles.binding', {
      mac: this.connectedControllerMac,
      appliedFor: this.bindingAppliedForMac,
      bindings: settings.controllerBindings,
      selected: settings.selectedControllerProfileId,
      profileIds: settings.controllerProfiles.map((profile) => profile.id)
    });
    if (!binding) {
      return settings;
    }
    this.bindingAppliedForMac = binding.appliedFor;
    return binding.profile ? this.settingsStore.selectControllerProfile(binding.profile) : settings;
  }

  /**
   * Records the container the connected bridge is on, so it is recognized,
   * named and ranked there after it disconnects. A bridge-only container is
   * remembered without replacing the bridge's controller-persona one.
   */
  private recordBridgeIdentityAssociation(): void {
    const uniqueId = this.connectedBridgeUniqueId;
    const devicePath = this.device?.path;
    if (uniqueId && devicePath) {
      this.recordBridgeContainer(uniqueId, devicePath);
    }
  }

  private recordBridgeContainer(uniqueId: string, devicePath: string): void {
    const containerId = this.bridgeCensus?.bridges.find((bridge) => (
      BridgeService.bridgePathsEqual(bridge.path, devicePath)
    ))?.containerId ?? null;
    if (!containerId) {
      return;
    }
    const bridgeIdentities = claimBridgeContainer(
      this.settingsStore.get().bridgeIdentities,
      uniqueId,
      containerId,
      isBridgeOnlyPath(devicePath)
    );
    if (bridgeIdentities) {
      this.snapshot.settings = this.settingsStore.update({ bridgeIdentities });
    }
  }

  async setBridgeLabel(uniqueId: string, label: string | null): Promise<BridgeSnapshot> {
    const normalizedUniqueId = uniqueId.toLowerCase();
    if (!/^[0-9a-f]{16}$/.test(normalizedUniqueId)) {
      throw new Error('Invalid bridge identity.');
    }
    const settings = this.settingsStore.get();
    if (normalizedUniqueId !== this.connectedBridgeUniqueId && !settings.bridgeIdentities[normalizedUniqueId]) {
      throw new Error('Bridge identity is not known to this app.');
    }
    const normalizedLabel = typeof label === 'string' ? label.trim().slice(0, 32) : '';
    this.snapshot.settings = this.settingsStore.update({
      bridgeIdentities: {
        ...settings.bridgeIdentities,
        [normalizedUniqueId]: {
          ...(settings.bridgeIdentities[normalizedUniqueId] ?? { containerId: null }),
          label: normalizedLabel || null
        }
      }
    });
    this.emitSnapshot();
    return this.getSnapshot();
  }

  private uniqueIdForCensusBridge(bridge: BridgeCensusEntry, settings: CompanionSettings): string | null {
    return uniqueIdForCensusRow(
      bridge,
      settings.bridgeIdentities,
      this.device?.path ?? null,
      this.connectedBridgeUniqueId
    );
  }

  private bridgeDevicesSnapshot(): BridgeDeviceCensus | null {
    if (!this.bridgeCensus) {
      return null;
    }
    const settings = this.settingsStore.get();
    const selectedPath = settings.selectedBridgePath;
    return {
      bridges: projectBridgeDevices({
        census: this.bridgeCensus.bridges,
        identities: settings.bridgeIdentities,
        selectedPath,
        selectedUniqueId: settings.selectedBridgeUniqueId,
        activePath: this.device?.path ?? null,
        activeUniqueId: this.connectedBridgeUniqueId
      }),
      directControllers: this.bridgeCensus.hidDevices
        .filter((device) => !device.isBridge)
        .map((device) => ({
          path: device.path,
          product: device.product,
          productId: device.productId
        })),
      selectedBridgePath: selectedPath
    };
  }

  async selectBridge(devicePath: string | null): Promise<BridgeSnapshot> {
    this.probedBridgePaths.clear();
    // A bridge from the list switches at once; only one the last census has
    // not seen waits for a new one, as in Kitsune Input.
    if (devicePath !== null && !this.bridgeCensusHasPath(devicePath)) {
      await this.refreshBridgeCensus();
    }
    let selectedPath: string | null = null;
    let selectedUniqueId: string | null = null;
    if (devicePath !== null) {
      const selected = this.bridgeCensus?.bridges.find((bridge) => (
        BridgeService.bridgePathsEqual(bridge.path, devicePath)
      ));
      if (!selected) {
        throw new Error('The selected bridge is no longer connected.');
      }
      selectedPath = selected.path;
      selectedUniqueId = this.uniqueIdForCensusBridge(selected, this.settingsStore.get());
    }
    const switchingDevices = Boolean(
      this.device
      && selectedPath
      && !BridgeService.bridgePathsEqual(this.device.path, selectedPath)
    );
    if (switchingDevices) {
      await this.stopControllerAudioPolling();
    }
    // Selecting a bridge stores the outgoing bridge's workspace and loads the
    // incoming one's; its controller is sent those settings on reconnect.
    this.snapshot.settings = this.settingsStore.update({
      selectedBridgePath: selectedPath,
      selectedBridgeUniqueId: selectedUniqueId
    });
    if (switchingDevices) {
      this.closeDevice();
    } else {
      this.syncAudioHelperBridgeTarget();
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  async refreshBridgeDevices(): Promise<BridgeSnapshot> {
    this.probedBridgePaths.clear();
    const [, rawDevices] = await Promise.all([
      this.refreshBridgeCensus(),
      this.refreshUnavailableDevices(true)
    ]);
    if (!this.device) {
      this.markBridgeUnavailableAfterDisconnect(rawDevices, this.normalFirmwarePresent(rawDevices));
    }
    this.emitSnapshot();
    return this.getSnapshot();
  }

  private async refreshUnavailableDevices(force = false): Promise<HidDeviceSummary[]> {
    if (this.device) {
      return this.unavailableDevices;
    }
    if (this.unavailableDiscoveryRequested && !force) {
      return this.unavailableDevices;
    }
    // The HID diagnostic scan performs a full system-wide enumeration. Keep the
    // initial scan used to classify normal controller firmware, but never
    // repeat it from the 500 ms poll. Explicit user refreshes and actual
    // transport-loss events may force another scan.
    this.unavailableDiscoveryRequested = true;
    this.unavailableDevices = await this.hidDiscovery.listDevices();
    return this.unavailableDevices;
  }

  private closeDevice(): void {
    const device = this.device;
    this.device = null;
    if (device) this.polling.resetSession(true);
    this.resetEvidence = null;
    this.connectedBridgeUniqueId = null;
    this.connectedControllerMac = null;
    this.bindingAppliedForMac = null;
    this.stickInputPreview = null;
    if (device) {
      try {
        device.removeAllListeners();
        device.close();
      } catch {
        // Ignore close races while Windows removes the WinUSB path.
      }
    }
    this.devicePath = null;
    this.audioStatus = null;
    this.incompatibleCompanionProtocolVersion = null;
    this.triggerTraceSupported = null;
    this.feedbackTraceSupported = null;
    this.firmwareLogEnabled = null;
    this.controllerPowerSavingActive = null;
    this.resetSystemAudioHapticsRecovery();
    this.systemAudioHapticsPassthroughActive = false;
    this.syncAudioHelperBridgeTarget();
    void this.stopControllerAudioPolling();
  }

  private markBridgeUnavailableAfterDisconnect(rawDevices: HidDeviceSummary[], normalFirmwarePresent = false): void {
    if (this.applyHostPersonaTransitionSnapshot(rawDevices)) {
      return;
    }

    this.polling.resetSession(true);
    this.noteControllerUnavailableForToasts();
    this.lowBatteryToastActive = false;
    this.snapshot = {
      state: normalFirmwarePresent ? 'normal-firmware' : 'no-bridge',
      message: normalFirmwarePresent
        ? 'Companion firmware required'
        : 'No bridge detected',
      status: null,
      settings: this.settingsStore.get(),
      diagnostics: this.withAudioDebugDiagnostics(emptyDiagnostics(rawDevices))
    };
  }

  private emitSnapshot(): void {
    this.polling.setControllerConnected(this.snapshot.status?.controllerConnected);
    const personaTransition = this.snapshot.state === 'transitioning'
      ? this.hostPersonaTransitionMaskSnapshot()
      : this.hostPersonaTransitionSnapshot();
    this.snapshot = {
      ...this.snapshot,
      personaTransition,
      bridgeDevices: this.bridgeDevicesSnapshot()
    };
    // Most calls change nothing the renderer shows. Compare first and deep-clone
    // only the snapshot that is actually delivered.
    const stickInputPreview = this.polling.previewActive(Date.now())
      ? this.stickInputPreview
      : null;
    const signature = JSON.stringify({
      state: this.snapshot.state,
      message: this.snapshot.message,
      status: this.snapshot.status
        ? {
            ...this.snapshot.status,
            uptimeSeconds: 0
          }
        : null,
      settings: this.snapshot.settings,
      personaTransition: this.snapshot.personaTransition,
      bridgeDevices: this.snapshot.bridgeDevices,
      stickInputPreview,
      bootloaderConfirmation: this.bootloaderConfirmation,
      diagnostics: {
        hidPath: this.snapshot.diagnostics.hidPath,
        protocolVersion: this.snapshot.diagnostics.protocolVersion,
        settingsRevision: this.snapshot.diagnostics.settingsRevision,
        lastAck: this.snapshot.diagnostics.lastAck,
        lastError: this.snapshot.diagnostics.lastError,
        firmwareUpdateAvailable: this.snapshot.diagnostics.firmwareUpdateAvailable,
        deviceIdentity: this.snapshot.diagnostics.deviceIdentity,
        resetEvidence: this.snapshot.diagnostics.resetEvidence ?? null,
        firmwareLogDirectory: this.snapshot.diagnostics.firmwareLogDirectory,
        firmwareLogPath: this.snapshot.diagnostics.firmwareLogPath,
        firmwareLogEnabled: this.snapshot.diagnostics.firmwareLogEnabled,
        firmwareLogDroppedBytes: this.snapshot.diagnostics.firmwareLogDroppedBytes,
        firmwareLogLastError: this.snapshot.diagnostics.firmwareLogLastError,
        audioDebugLogPath: this.snapshot.diagnostics.audioDebugLogPath,
        audioDebugLogLineCount: this.snapshot.diagnostics.audioDebugLogLines.length,
        audioDebugLogTail: this.snapshot.diagnostics.audioDebugLogLines.at(-1) ?? null,
        audioDebugDroppedCount: this.snapshot.diagnostics.audioDebugDroppedCount,
        triggerTraceLineCount: this.snapshot.diagnostics.triggerTraceLines.length,
        triggerTraceTail: this.snapshot.diagnostics.triggerTraceLines.at(-1) ?? null,
        triggerTraceDroppedCount: this.snapshot.diagnostics.triggerTraceDroppedCount,
        feedbackTraceLineCount: this.snapshot.diagnostics.feedbackTraceLines.length,
        feedbackTraceTail: this.snapshot.diagnostics.feedbackTraceLines.at(-1) ?? null,
        feedbackTraceDroppedCount: this.snapshot.diagnostics.feedbackTraceDroppedCount,
        audioStatus: this.snapshot.diagnostics.audioStatus
      }
    });
    if (signature === this.lastEmittedSnapshotSignature) {
      return;
    }
    this.lastEmittedSnapshotSignature = signature;
    this.emit('snapshot', this.getSnapshot());
  }
}

import { invokeBridgeCore } from './bridge-core';
import type { BridgeWorkspace, CompanionSettings } from '../shared/types';

// Each bridge keeps its own profiles and controller settings, as in Kitsune
// Input. The live settings always hold the selected bridge's workspace; every
// write stores them under that bridge's key, and selecting another bridge
// stores the outgoing workspace and loads the incoming one in the same write.

/** Every per-bridge setting. Anything else in CompanionSettings stays app-wide. */
export const BRIDGE_WORKSPACE_KEYS = [
  'leftStickRadialDeadzonePercent', 'rightStickRadialDeadzonePercent',
  'hapticsEnabled', 'hapticsGainPercent', 'feedbackBoostEnabled', 'hapticsBufferLength',
  'classicRumbleEnabled', 'classicRumbleGainPercent', 'classicRumbleV1Enabled',
  'adaptiveTriggersEnabled', 'triggerEffectIntensityPercent', 'triggerTestMode',
  'speakerEnabled', 'speakerVolumePercent', 'speakerGainLevel',
  'speakerGainAutoEnabled', 'headphonesOnlyEnabled',
  'micVolumePercent', 'micMuted',
  'audioReactiveHapticsEnabled', 'audioReactiveHapticsSource', 'audioReactiveHapticsMode',
  'audioReactiveHapticsGainPercent', 'audioReactiveHapticsBassFocus', 'audioReactiveHapticsResponse',
  'audioReactiveHapticsAttack', 'audioReactiveHapticsRelease',
  'lightbarEnabled', 'lightbarColor', 'lightbarBrightnessPercent',
  'lightbarOverrideEnabled', 'lightbarRestoreEnabled', 'lightbarBatteryMode',
  'muteButtonMode', 'muteKeyboardUsage', 'muteKeyboardModifiers', 'muteKeyboardBehavior',
  'muteKeyboardChordStarterEnabled', 'edgeProfileSwitchingBlocked',
  'ledEnabled', 'playerLedEnabled', 'idleDisconnectEnabled', 'idleDisconnectTimeoutMinutes',
  'usbSuspendDisconnectEnabled', 'dockPowerOffEnabled', 'wakeOnConnectEnabled',
  'sleepKeybindEnabled', 'speakerVolumeShortcutEnabled',
  'pollingRateMode', 'hostPersonaMode', 'duplexMicEnabled', 'controllerPowerSavingEnabled',
  'controllerBindings',
  'selectedControllerProfileId', 'controllerProfiles',
  'selectedButtonRemappingProfileId', 'buttonRemappingProfiles', 'buttonRemappingDraft',
  'chordFunctions', 'chordAssignments'
] as const satisfies readonly (keyof BridgeWorkspace)[];

/** A bridge's unique ID once its firmware has reported it, else its device path. */
export function bridgeWorkspaceKey(
  uniqueId: string | null | undefined,
  path: string | null | undefined
): string | null {
  return invokeBridgeCore('settings.workspace', {
    action: 'key', settings: { selectedBridgeUniqueId: uniqueId, selectedBridgePath: path }
  });
}

export function isBridgeWorkspaceKey(key: string): boolean {
  return invokeBridgeCore('settings.workspaceKeyValid', { key });
}

export function captureBridgeWorkspace(settings: CompanionSettings): BridgeWorkspace {
  return invokeBridgeCore('settings.workspace', { action: 'capture', settings, keys: BRIDGE_WORKSPACE_KEYS });
}

export function saveSelectedBridgeWorkspace(settings: CompanionSettings): CompanionSettings {
  return invokeBridgeCore('settings.workspace', { action: 'save', settings, keys: BRIDGE_WORKSPACE_KEYS });
}

export function transitionBridgeWorkspace(
  previous: CompanionSettings,
  next: CompanionSettings,
  defaults: BridgeWorkspace
): CompanionSettings {
  return invokeBridgeCore('settings.workspace', {
    action: 'transition', settings: next, previous, defaults, keys: BRIDGE_WORKSPACE_KEYS
  });
}

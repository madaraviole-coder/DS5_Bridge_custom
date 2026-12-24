import { invokeBridgeCore } from './bridge-core';
import path from 'node:path';
import {
  AUDIO_INTERLEAVE_DEFAULT,
  BRIDGE_PRESET_IDS,
  CHORD_ASSIGNABLE_BUTTON_IDS,
  CHORD_STARTER_IDS,
  DEFAULT_BUTTON_REMAP_PROFILE,
  DEFAULT_BUTTON_REMAP_PROFILE_ID,
  DEFAULT_CONTROLLER_PROFILE_ID,
  REMAP_BUTTON_IDS,
} from '../shared/protocol';
import type {
  BridgePresetId,
  ButtonRemapMap,
  ButtonRemapProfile,
  ControllerProfile,
  ControllerProfileSettings,
  ChordAssignment,
  ChordFunction,
  RemapButtonId
} from '../shared/protocol';
import { isUiScalePercent, isUiTextScalePercent, UI_SCALE_PERCENTS, UI_TEXT_SCALE_PERCENTS } from '../shared/types';
import { isUiThemePreset, UI_THEME_PRESETS } from '../shared/ui-theme';
import { SYSTEM_UI_LOCALE, normalizeUiLocalePreference } from '../shared/ui-locale-matching';
export { normalizeUiLocalePreference };
import type {
  CompanionSettings,
  GameProfile,
  GyroSettings,
  ModsServerSettings,
  MultiActionsSettings,
  PcWakeSettings,
  StickCurveSettings,
  TurboSettings,
  UiScalePercent,
  UiTextScalePercent,
  UiThemePreset,
  VirtualCursorSettings
} from '../shared/types';
import { BRIDGE_WORKSPACE_KEYS, saveSelectedBridgeWorkspace } from './settings-bridge-workspaces';
import { DEFAULT_TOUCHPAD_SETTINGS, type TouchpadSettings } from '../shared/touchpad-gestures';

export const DEFAULT_GYRO_SETTINGS: GyroSettings = {
  enabled: false,
  sensitivityYaw: 1.0,
  sensitivityPitch: 1.0,
  deadzone: 2,
  smoothFilter: 4,
  activationMode: 'always-on',
  activationButton: 'l2',
  triggerThresholdPercent: 10,
  flickStickEnabled: false,
  flickStickThresholdPercent: 85,
  flickStickSnapDegrees: 45,
  flickStickTurnMode: 'smooth',
  flickStickSmoothDurationMs: 100,
  invertPitch: false,
  invertYaw: false
};

export const DEFAULT_STICK_CURVE_SETTINGS: StickCurveSettings = {
  left: {
    curveType: 'linear',
    innerDeadzonePercent: 0,
    outerDeadzonePercent: 0,
    antiDeadzonePercent: 0,
    exponent: 1.0,
    maxRangePercent: 100
  },
  right: {
    curveType: 'linear',
    innerDeadzonePercent: 0,
    outerDeadzonePercent: 0,
    antiDeadzonePercent: 0,
    exponent: 1.0,
    maxRangePercent: 100
  }
};

export const DEFAULT_MULTI_ACTIONS_SETTINGS: MultiActionsSettings = {
  enabled: false,
  sequences: []
};

export const DEFAULT_VIRTUAL_CURSOR_SETTINGS: VirtualCursorSettings = {
  enabled: false,
  controlStick: 'left',
  pointerSpeed: 12,
  scrollSpeed: 10,
  deadzonePercent: 15,
  leftClickButton: 'cross',
  rightClickButton: 'circle',
  middleClickButton: 'square',
  scrollUpButton: 'dpad-up',
  scrollDownButton: 'dpad-down',
  virtualKeyboardShortcut: 'options'
};

export const DEFAULT_PC_WAKE_SETTINGS: PcWakeSettings = {
  enabled: false,
  targetMacAddress: '',
  broadcastIpAddress: '255.255.255.255',
  udpPort: 9,
  wakeOnControllerConnect: false
};

export const DEFAULT_MODS_SERVER_SETTINGS: ModsServerSettings = {
  enabled: false,
  port: 45454,
  authToken: 'kitsune-local-key',
  allowMCP: true,
  corsAllowedOrigins: ['*']
};

export const DEFAULT_TURBO_SETTINGS: TurboSettings = {
  enabled: false,
  speedCps: 8,
  humanize: true,
  buttonsMask: 0
};

const DEFAULT_CONTROLLER_PROFILE_SETTINGS: ControllerProfileSettings = {
  leftStickRadialDeadzonePercent: 0,
  rightStickRadialDeadzonePercent: 0,
  hapticsEnabled: true,
  hapticsGainPercent: 100,
  feedbackBoostEnabled: false,
  classicRumbleEnabled: true,
  classicRumbleGainPercent: 100,
  classicRumbleV1Enabled: false,
  adaptiveTriggersEnabled: true,
  triggerEffectIntensityPercent: 100,
  triggerTestMode: 'feedback',
  speakerEnabled: true,
  speakerVolumePercent: 100,
  micVolumePercent: 100,
  micMuted: false,
  audioReactiveHapticsEnabled: false,
  audioReactiveHapticsSource: 'system-audio',
  audioReactiveHapticsMode: 'mix',
  audioReactiveHapticsGainPercent: 100,
  audioReactiveHapticsBassFocus: 'balanced',
  audioReactiveHapticsResponse: 'balanced',
  audioReactiveHapticsAttack: 'balanced',
  audioReactiveHapticsRelease: 'balanced',
  lightbarEnabled: true,
  lightbarColor: '#0000ff',
  lightbarBrightnessPercent: 100,
  lightbarOverrideEnabled: false,
  muteButtonMode: 'normal',
  muteKeyboardUsage: 0x68,
  muteKeyboardModifiers: 0,
  muteKeyboardBehavior: 'tap',
  muteKeyboardChordStarterEnabled: false,
  edgeProfileSwitchingBlocked: false,
  sleepKeybindEnabled: false,
  speakerVolumeShortcutEnabled: false,
  pollingRateMode: '1000',
  hostPersonaMode: 'dualsense',
  duplexMicEnabled: true,
  controllerPowerSavingEnabled: false
};

const DEFAULT_CONTROLLER_PROFILE: ControllerProfile = {
  id: DEFAULT_CONTROLLER_PROFILE_ID,
  name: 'Default',
  settings: { ...DEFAULT_CONTROLLER_PROFILE_SETTINGS }
};

const CONTROLLER_PROFILE_SETTING_KEYS = new Set<keyof ControllerProfileSettings>([
  'leftStickRadialDeadzonePercent',
  'rightStickRadialDeadzonePercent',
  'hapticsEnabled',
  'hapticsGainPercent',
  'feedbackBoostEnabled',
  'classicRumbleEnabled',
  'classicRumbleGainPercent',
  'classicRumbleV1Enabled',
  'adaptiveTriggersEnabled',
  'triggerEffectIntensityPercent',
  'triggerTestMode',
  'speakerEnabled',
  'speakerVolumePercent',
  'micVolumePercent',
  'micMuted',
  'audioReactiveHapticsEnabled',
  'audioReactiveHapticsSource',
  'audioReactiveHapticsMode',
  'audioReactiveHapticsGainPercent',
  'audioReactiveHapticsBassFocus',
  'audioReactiveHapticsResponse',
  'audioReactiveHapticsAttack',
  'audioReactiveHapticsRelease',
  'lightbarEnabled',
  'lightbarColor',
  'lightbarBrightnessPercent',
  'lightbarOverrideEnabled',
  'muteButtonMode',
  'muteKeyboardUsage',
  'muteKeyboardModifiers',
  'muteKeyboardBehavior',
  'muteKeyboardChordStarterEnabled',
  'edgeProfileSwitchingBlocked',
  'sleepKeybindEnabled',
  'speakerVolumeShortcutEnabled',
  'pollingRateMode',
  'hostPersonaMode',
  'duplexMicEnabled',
  'controllerPowerSavingEnabled'
]);

export const DEFAULT_SETTINGS: CompanionSettings = {
  selectedPresetId: 'balanced',
  uiScalePercent: 100,
  uiTextScalePercent: 100,
  uiThemePreset: 'dark',
  uiLocale: SYSTEM_UI_LOCALE,
  launchAtStartupEnabled: false,
  startHiddenEnabled: false,
  showBatteryPercentTrayIcon: false,
  closeButtonQuits: false,
  kitsuneInputPromotionDismissed: false,
  kitsuneInputLaunchOfferShown: false,
  firmwareLogDirectory: null,
  leftStickRadialDeadzonePercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.leftStickRadialDeadzonePercent,
  rightStickRadialDeadzonePercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.rightStickRadialDeadzonePercent,
  hapticsEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.hapticsEnabled,
  hapticsGainPercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.hapticsGainPercent,
  feedbackBoostEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.feedbackBoostEnabled,
  hapticsBufferLength: 64,
  audioInterleaveMaxConsecutiveAudioSends: AUDIO_INTERLEAVE_DEFAULT.maxConsecutiveAudioSends,
  audioInterleaveStateMaxAgeUs: AUDIO_INTERLEAVE_DEFAULT.stateMaxAgeUs,
  classicRumbleEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.classicRumbleEnabled,
  classicRumbleGainPercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.classicRumbleGainPercent,
  classicRumbleV1Enabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.classicRumbleV1Enabled,
  adaptiveTriggersEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.adaptiveTriggersEnabled,
  triggerEffectIntensityPercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.triggerEffectIntensityPercent,
  triggerTestMode: DEFAULT_CONTROLLER_PROFILE_SETTINGS.triggerTestMode,
  speakerEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.speakerEnabled,
  speakerVolumePercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.speakerVolumePercent,
  speakerGainLevel: 4,
  speakerGainAutoEnabled: false,
  headphonesOnlyEnabled: false,
  selectedBridgePath: null,
  selectedBridgeUniqueId: null,
  bridgeIdentities: {},
  bridgeWorkspaces: {},
  controllerBindings: {},
  micVolumePercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.micVolumePercent,
  micMuted: DEFAULT_CONTROLLER_PROFILE_SETTINGS.micMuted,
  audioReactiveHapticsEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.audioReactiveHapticsEnabled,
  audioReactiveHapticsSource: DEFAULT_CONTROLLER_PROFILE_SETTINGS.audioReactiveHapticsSource,
  audioReactiveHapticsMode: DEFAULT_CONTROLLER_PROFILE_SETTINGS.audioReactiveHapticsMode,
  audioReactiveHapticsGainPercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.audioReactiveHapticsGainPercent,
  audioReactiveHapticsBassFocus: DEFAULT_CONTROLLER_PROFILE_SETTINGS.audioReactiveHapticsBassFocus,
  audioReactiveHapticsResponse: DEFAULT_CONTROLLER_PROFILE_SETTINGS.audioReactiveHapticsResponse,
  audioReactiveHapticsAttack: DEFAULT_CONTROLLER_PROFILE_SETTINGS.audioReactiveHapticsAttack,
  audioReactiveHapticsRelease: DEFAULT_CONTROLLER_PROFILE_SETTINGS.audioReactiveHapticsRelease,
  lightbarEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.lightbarEnabled,
  lightbarColor: DEFAULT_CONTROLLER_PROFILE_SETTINGS.lightbarColor,
  lightbarBrightnessPercent: DEFAULT_CONTROLLER_PROFILE_SETTINGS.lightbarBrightnessPercent,
  lightbarOverrideEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.lightbarOverrideEnabled,
  lightbarRestoreEnabled: true,
  lightbarBatteryMode: 'off',
  muteButtonMode: DEFAULT_CONTROLLER_PROFILE_SETTINGS.muteButtonMode,
  muteKeyboardUsage: DEFAULT_CONTROLLER_PROFILE_SETTINGS.muteKeyboardUsage,
  muteKeyboardModifiers: DEFAULT_CONTROLLER_PROFILE_SETTINGS.muteKeyboardModifiers,
  muteKeyboardBehavior: DEFAULT_CONTROLLER_PROFILE_SETTINGS.muteKeyboardBehavior,
  muteKeyboardChordStarterEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.muteKeyboardChordStarterEnabled,
  edgeProfileSwitchingBlocked: DEFAULT_CONTROLLER_PROFILE_SETTINGS.edgeProfileSwitchingBlocked,
  ledEnabled: true,
  playerLedEnabled: true,
  idleDisconnectEnabled: true,
  idleDisconnectTimeoutMinutes: 15,
  usbSuspendDisconnectEnabled: true,
  dockPowerOffEnabled: true,
  wakeOnConnectEnabled: true,
  sleepKeybindEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.sleepKeybindEnabled,
  speakerVolumeShortcutEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.speakerVolumeShortcutEnabled,
  pollingRateMode: DEFAULT_CONTROLLER_PROFILE_SETTINGS.pollingRateMode,
  hostPersonaMode: 'dualsense',
  notifyControllerConnection: false,
  notifyLowBattery: false,
  notifyPersonaChange: true,
  notifyMicMute: false,
  duplexMicEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.duplexMicEnabled,
  controllerPowerSavingEnabled: DEFAULT_CONTROLLER_PROFILE_SETTINGS.controllerPowerSavingEnabled,
  selectedControllerProfileId: DEFAULT_CONTROLLER_PROFILE_ID,
  controllerProfiles: [DEFAULT_CONTROLLER_PROFILE],
  selectedButtonRemappingProfileId: DEFAULT_BUTTON_REMAP_PROFILE_ID,
  buttonRemappingProfiles: [DEFAULT_BUTTON_REMAP_PROFILE],
  buttonRemappingDraft: { ...DEFAULT_BUTTON_REMAP_PROFILE.mappings },
  chordFunctions: [],
  chordAssignments: [],
  touchpadSettings: { ...DEFAULT_TOUCHPAD_SETTINGS },
  turboSettings: { ...DEFAULT_TURBO_SETTINGS },
  gyroSettings: { ...DEFAULT_GYRO_SETTINGS },
  stickCurveSettings: { ...DEFAULT_STICK_CURVE_SETTINGS },
  multiActionsSettings: { ...DEFAULT_MULTI_ACTIONS_SETTINGS },
  virtualCursorSettings: { ...DEFAULT_VIRTUAL_CURSOR_SETTINGS },
  pcWakeSettings: { ...DEFAULT_PC_WAKE_SETTINGS },
  modsServerSettings: { ...DEFAULT_MODS_SERVER_SETTINGS },
  gameProfileAutoSwitchEnabled: true,
  gameProfiles: []
};

export function normalizeUiScalePercent(value: unknown): UiScalePercent {
  return isUiScalePercent(value) ? value : DEFAULT_SETTINGS.uiScalePercent;
}

export function normalizeUiTextScalePercent(value: unknown): UiTextScalePercent {
  return isUiTextScalePercent(value) ? value : DEFAULT_SETTINGS.uiTextScalePercent;
}

/**
 * Schema 4 and earlier zoomed the window by the raw percentage. Schema 5 adds a
 * 1.25 base zoom, so each saved choice maps to the option with the same size.
 */
const LEGACY_UI_SCALE_PERCENTS: Readonly<Record<number, UiScalePercent>> = {
  75: 60,
  100: 80,
  125: 100,
  150: 120
};

export function migrateLegacyUiScalePercent(value: unknown): UiScalePercent {
  // The legacy default was 100%, which keeps its size at 80%.
  return typeof value === 'number' && LEGACY_UI_SCALE_PERCENTS[value] !== undefined
    ? LEGACY_UI_SCALE_PERCENTS[value]
    : LEGACY_UI_SCALE_PERCENTS[100];
}

export function normalizeUiThemePreset(value: unknown): UiThemePreset {
  return isUiThemePreset(value) ? value : DEFAULT_SETTINGS.uiThemePreset;
}

function cloneRemapMap(map: ButtonRemapMap): ButtonRemapMap {
  return { ...map };
}

function cloneControllerProfileSettings(settings: ControllerProfileSettings): ControllerProfileSettings {
  return { ...settings };
}

export function controllerProfileSettingsFrom(settings: CompanionSettings): ControllerProfileSettings {
  return {
    leftStickRadialDeadzonePercent: settings.leftStickRadialDeadzonePercent,
    rightStickRadialDeadzonePercent: settings.rightStickRadialDeadzonePercent,
    hapticsEnabled: settings.hapticsEnabled,
    hapticsGainPercent: settings.hapticsGainPercent,
    feedbackBoostEnabled: settings.feedbackBoostEnabled,
    classicRumbleEnabled: settings.classicRumbleEnabled,
    classicRumbleGainPercent: settings.classicRumbleGainPercent,
    classicRumbleV1Enabled: settings.classicRumbleV1Enabled,
    adaptiveTriggersEnabled: settings.adaptiveTriggersEnabled,
    triggerEffectIntensityPercent: settings.triggerEffectIntensityPercent,
    triggerTestMode: settings.triggerTestMode,
    speakerEnabled: settings.speakerEnabled,
    speakerVolumePercent: settings.speakerVolumePercent,
    micVolumePercent: settings.micVolumePercent,
    micMuted: settings.micMuted,
    audioReactiveHapticsEnabled: settings.audioReactiveHapticsEnabled,
    audioReactiveHapticsSource: settings.audioReactiveHapticsSource,
    audioReactiveHapticsMode: settings.audioReactiveHapticsMode,
    audioReactiveHapticsGainPercent: settings.audioReactiveHapticsGainPercent,
    audioReactiveHapticsBassFocus: settings.audioReactiveHapticsBassFocus,
    audioReactiveHapticsResponse: settings.audioReactiveHapticsResponse,
    audioReactiveHapticsAttack: settings.audioReactiveHapticsAttack,
    audioReactiveHapticsRelease: settings.audioReactiveHapticsRelease,
    lightbarEnabled: settings.lightbarEnabled,
    lightbarColor: settings.lightbarColor,
    lightbarBrightnessPercent: settings.lightbarBrightnessPercent,
    lightbarOverrideEnabled: settings.lightbarOverrideEnabled,
    muteButtonMode: settings.muteButtonMode,
    muteKeyboardUsage: settings.muteKeyboardUsage,
    muteKeyboardModifiers: settings.muteKeyboardModifiers,
    muteKeyboardBehavior: settings.muteKeyboardBehavior,
    muteKeyboardChordStarterEnabled: settings.muteKeyboardChordStarterEnabled,
    edgeProfileSwitchingBlocked: settings.edgeProfileSwitchingBlocked,
    sleepKeybindEnabled: settings.sleepKeybindEnabled,
    speakerVolumeShortcutEnabled: settings.speakerVolumeShortcutEnabled,
    pollingRateMode: settings.pollingRateMode,
    hostPersonaMode: settings.hostPersonaMode,
    duplexMicEnabled: settings.duplexMicEnabled,
    controllerPowerSavingEnabled: settings.controllerPowerSavingEnabled
  };
}

function profilePatch(
  settings: CompanionSettings,
  kind: 'controller' | 'remap',
  action: string,
  args: { id?: string; name?: string; candidate?: Omit<GameProfile, "id"> & { id?: string } } = {}
): Partial<CompanionSettings> | null {
  return invokeBridgeCore('settings.profile', {
    ...args, settings, action, kind, keys: [...CONTROLLER_PROFILE_SETTING_KEYS],
    defaultProfile: kind === 'remap' ? DEFAULT_BUTTON_REMAP_PROFILE : DEFAULT_CONTROLLER_PROFILE
  });
}

function cloneSettings(settings: CompanionSettings): CompanionSettings {
  return {
    ...settings,
    bridgeIdentities: Object.fromEntries(
      Object.entries(settings.bridgeIdentities).map(([uniqueId, identity]) => [uniqueId, {
        ...identity,
        ...(identity.containerIds ? { containerIds: [...identity.containerIds] } : {})
      }])
    ),
    bridgeWorkspaces: structuredClone(settings.bridgeWorkspaces),
    controllerBindings: { ...settings.controllerBindings },
    controllerProfiles: settings.controllerProfiles.map((profile) => ({
      ...profile,
      settings: cloneControllerProfileSettings(profile.settings)
    })),
    buttonRemappingProfiles: settings.buttonRemappingProfiles.map((profile) => ({
      ...profile,
      mappings: cloneRemapMap(profile.mappings)
    })),
    buttonRemappingDraft: cloneRemapMap(settings.buttonRemappingDraft),
    chordFunctions: settings.chordFunctions.map((func) => ({ ...func })),
    chordAssignments: settings.chordAssignments.map((assignment) => ({ ...assignment })),
    gameProfiles: (settings.gameProfiles ?? []).map((profile) => ({ ...profile })),
    gyroSettings: settings.gyroSettings ? { ...settings.gyroSettings } : undefined,
    stickCurveSettings: settings.stickCurveSettings ? {
      left: { ...settings.stickCurveSettings.left },
      right: { ...settings.stickCurveSettings.right }
    } : undefined,
    multiActionsSettings: settings.multiActionsSettings ? {
      enabled: settings.multiActionsSettings.enabled,
      sequences: settings.multiActionsSettings.sequences.map((s) => ({
        ...s,
        steps: s.steps.map((st) => ({ ...st }))
      }))
    } : undefined,
    virtualCursorSettings: settings.virtualCursorSettings ? { ...settings.virtualCursorSettings } : undefined,
    pcWakeSettings: settings.pcWakeSettings ? { ...settings.pcWakeSettings } : undefined,
    modsServerSettings: settings.modsServerSettings ? {
      ...settings.modsServerSettings,
      corsAllowedOrigins: [...settings.modsServerSettings.corsAllowedOrigins]
    } : undefined,
  };
}

type PersistedSettings = Partial<CompanionSettings> & {
  customProfile?: Partial<CompanionSettings>;
  settingsSchemaVersion?: number;
};

export const CURRENT_SETTINGS_SCHEMA_VERSION = 5;
const NORMALIZATION_SCHEMA = {
  defaults: DEFAULT_SETTINGS,
  defaultController: DEFAULT_CONTROLLER_PROFILE,
  defaultRemap: DEFAULT_BUTTON_REMAP_PROFILE,
  workspaceKeys: BRIDGE_WORKSPACE_KEYS,
  controllerKeys: [...CONTROLLER_PROFILE_SETTING_KEYS],
  presetIds: BRIDGE_PRESET_IDS,
  uiScales: UI_SCALE_PERCENTS,
  textScales: UI_TEXT_SCALE_PERCENTS,
  themes: UI_THEME_PRESETS,
  buttons: REMAP_BUTTON_IDS,
  chordStarters: CHORD_STARTER_IDS,
  chordButtons: CHORD_ASSIGNABLE_BUTTON_IDS
};

function normalizationInput(value: Partial<CompanionSettings> | null | undefined) {
  return {
    ...NORMALIZATION_SCHEMA,
    value,
    locale: normalizeUiLocalePreference(value?.uiLocale),
    trustedWorkspaces: Boolean(value?.bridgeWorkspaces && normalizedBridgeWorkspaceMaps.has(value.bridgeWorkspaces))
  };
}

function normalizeSettings(value: Partial<CompanionSettings> | null | undefined): CompanionSettings {
  return withTrustedBridgeWorkspaces(invokeBridgeCore('settings.normalize', normalizationInput(value)));
}

type SettingsMutation = { settings: CompanionSettings; custom: CompanionSettings };

function customSettingsFrom(value: Partial<CompanionSettings> | null | undefined): CompanionSettings {
  return normalizeSettings({ ...value, selectedPresetId: 'custom' });
}

export class SettingsStore {
  private readonly filePath: string;
  private settings: CompanionSettings;
  private customSettings: CompanionSettings;
  private lastWrittenText: string | null = null;

  constructor(public readonly userDataPath: string) {
    this.filePath = path.join(userDataPath, 'settings.json');
    const persisted = this.read();
    this.settings = persisted.settings;
    this.customSettings = persisted.customSettings;
  }

  get(): CompanionSettings {
    return cloneSettings(this.settings);
  }

  update(next: Partial<CompanionSettings>): CompanionSettings {
    const changes = invokeBridgeCore<SettingsMutation>('settings.update', {
      ...normalizationInput({ ...this.settings, ...next }),
      previous: this.settings,
      custom: this.customSettings,
      changed: Object.keys(next),
      selectedControllerChanged: next.selectedControllerProfileId !== undefined
    });
    return this.commit(changes);
  }

  applyPreset(
    presetId: BridgePresetId,
    presetSettings?: Partial<CompanionSettings>
  ): CompanionSettings {
    const next = invokeBridgeCore<{
      settings: CompanionSettings;
      custom: CompanionSettings;
      normalize: boolean;
    }>('settings.preset', {
      settings: this.settings, custom: this.customSettings, preset: presetId,
      presetIds: BRIDGE_PRESET_IDS, fallbackPreset: DEFAULT_SETTINGS.selectedPresetId, patch: presetSettings
    });
    this.customSettings = next.custom;
    this.settings = next.normalize ? normalizeSettings(next.settings) : withTrustedBridgeWorkspaces(next.settings);
    this.write();
    return this.get();
  }

  restoreDefaults(): CompanionSettings {
    this.settings = normalizeSettings(invokeBridgeCore('settings.defaults', {
      settings: this.settings, defaults: DEFAULT_SETTINGS, defaultController: DEFAULT_CONTROLLER_PROFILE
    }));
    this.customSettings = customSettingsFrom(this.settings);
    this.write();
    return this.get();
  }

  selectControllerProfile(profileId: string): CompanionSettings {
    return this.changeProfile('controller', 'select', { id: profileId });
  }

  saveControllerProfile(name?: string): CompanionSettings {
    return this.changeProfile('controller', 'save', { name, id: 'profile-' + Date.now().toString(36) });
  }

  updateControllerProfile(profileId: string): CompanionSettings {
    return this.changeProfile('controller', 'update', { id: profileId });
  }

  renameControllerProfile(profileId: string, name: string): CompanionSettings {
    return this.changeProfile('controller', 'rename', { id: profileId, name });
  }

  deleteControllerProfile(profileId: string): CompanionSettings {
    return this.changeProfile('controller', 'delete', { id: profileId });
  }

  setButtonRemap(buttonId: RemapButtonId, targetId: RemapButtonId): CompanionSettings {
    const changes = invokeBridgeCore<SettingsMutation | null>('settings.remapButton', {
      ...normalizationInput(this.settings), custom: this.customSettings, button: buttonId, target: targetId
    });
    return changes ? this.commit(changes) : this.get();
  }

  selectButtonRemappingProfile(profileId: string): CompanionSettings {
    return this.changeProfile('remap', 'select', { id: profileId });
  }

  saveButtonRemappingProfile(name?: string): CompanionSettings {
    return this.changeProfile('remap', 'save', { name, id: 'profile-' + Date.now().toString(36) });
  }

  updateButtonRemappingProfile(profileId: string): CompanionSettings {
    return this.changeProfile('remap', 'update', { id: profileId });
  }

  renameButtonRemappingProfile(profileId: string, name: string): CompanionSettings {
    return this.changeProfile('remap', 'rename', { id: profileId, name });
  }

  deleteButtonRemappingProfile(profileId: string): CompanionSettings {
    return this.changeProfile('remap', 'delete', { id: profileId });
  }

  restoreButtonRemappingDefaults(): CompanionSettings {
    return this.changeProfile('remap', 'restore');
  }

  setChordConfiguration(functions: ChordFunction[], assignments: ChordAssignment[]): CompanionSettings {
    return this.update({
      chordFunctions: functions,
      chordAssignments: assignments
    });
  }

  setChordFunctions(functions: ChordFunction[]): CompanionSettings {
    return this.update({
      chordFunctions: functions,
      chordAssignments: this.settings.chordAssignments
    });
  }

  setChordAssignments(assignments: ChordAssignment[]): CompanionSettings {
    return this.update({
      chordAssignments: assignments
    });
  }

  setTouchpadSettings(touchpadSettings: TouchpadSettings): CompanionSettings {
    return this.update({
      touchpadSettings
    });
  }

  setTurboSettings(turboSettings: TurboSettings): CompanionSettings {
    return this.update({
      turboSettings
    });
  }

  private read(): { settings: CompanionSettings; customSettings: CompanionSettings } {
    try {
      const parsed = invokeBridgeCore<PersistedSettings>('settings.read', { path: this.filePath });
      const settings = normalizeSettings(parsed);
      const fallbackCustom = settings.selectedPresetId === 'custom' ? settings : DEFAULT_SETTINGS;
      return {
        settings,
        customSettings: customSettingsFrom(parsed.customProfile ?? fallbackCustom)
      };
    } catch {
      return {
        settings: cloneSettings(DEFAULT_SETTINGS),
        customSettings: customSettingsFrom(DEFAULT_SETTINGS)
      };
    }
  }

  setGameProfileAutoSwitchEnabled(enabled: boolean): CompanionSettings {
    return this.update({ gameProfileAutoSwitchEnabled: Boolean(enabled) });
  }

  saveGameProfile(candidate: Omit<GameProfile, 'id'> & { id?: string }): CompanionSettings {
    const id = 'game-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 7);
    return this.changeProfile('controller', 'game-save', { candidate, id });
  }

  updateGameProfile(profile: GameProfile): CompanionSettings {
    return this.saveGameProfile(profile);
  }

  deleteGameProfile(profileId: string): CompanionSettings {
    return this.changeProfile('controller', 'game-delete', { id: profileId });
  }

  private changeProfile(
    kind: 'controller' | 'remap',
    action: string,
    args?: Parameters<typeof profilePatch>[3]
  ): CompanionSettings {
    const patch = profilePatch(this.settings, kind, action, args);
    return patch ? this.update(patch) : this.get();
  }

  private commit(changes: SettingsMutation): CompanionSettings {
    this.settings = withTrustedBridgeWorkspaces(changes.settings);
    this.customSettings = changes.custom;
    this.write();
    return this.get();
  }

  private write(): void {
    this.settings = withTrustedBridgeWorkspaces(saveSelectedBridgeWorkspace(this.settings));
    this.lastWrittenText = invokeBridgeCore('settings.write', {
      path: this.filePath, settings: this.settings, custom: this.customSettings, lastWritten: this.lastWrittenText
    });
  }
}

// Workspace maps are replaced, never mutated, so one already normalized can be
// reused as-is when the live settings are normalized again.
const normalizedBridgeWorkspaceMaps = new WeakSet<object>();

/** Maps built from normalized live settings need no second normalization. */
function withTrustedBridgeWorkspaces(settings: CompanionSettings): CompanionSettings {
  normalizedBridgeWorkspaceMaps.add(settings.bridgeWorkspaces);
  return settings;
}

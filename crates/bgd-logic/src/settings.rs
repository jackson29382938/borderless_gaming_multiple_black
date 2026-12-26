//! What the app saves: the settings eframe stores and the crash-safe mode
//! state in `mode-state.ron`, with their version and migration rules.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{Mode, OutputSnapshot, Resolution, ScreenArea};

pub const CURRENT_SETTINGS_VERSION: u8 = 2;
pub const CURRENT_MODE_STATE_VERSION: u8 = 2;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct FeatureChoices {
    pub change_resolution: bool,
    pub change_output_device: bool,
    pub taskbar_auto_hide: bool,
    pub desktop_icons: bool,
    pub desktop_background: bool,
    pub minimize_all_windows: bool,
    /// Only acts when the chosen monitor is not already the primary one.
    pub make_monitor_primary: bool,
    /// Where the game's picture sits on the monitor when the driver does not.
    pub screen_area: ScreenArea,
    /// Minimizing, freezing and quitting apps leave other monitors alone.
    pub single_display: bool,
    pub boost_performance: bool,
    pub auto_freeze: bool,
    pub performance_power_on_ac: bool,
}

impl Default for FeatureChoices {
    fn default() -> Self {
        Self {
            change_resolution: true,
            change_output_device: false,
            taskbar_auto_hide: true,
            desktop_icons: true,
            desktop_background: true,
            minimize_all_windows: true,
            make_monitor_primary: true,
            screen_area: ScreenArea::default(),
            single_display: false,
            boost_performance: true,
            auto_freeze: false,
            performance_power_on_ac: false,
        }
    }
}

impl FeatureChoices {
    /// The software area replaces the driver mode, so only one of them acts.
    pub fn uses_area(&self) -> bool {
        self.change_resolution && self.screen_area.is_active()
    }

    pub fn changes_driver_resolution(&self) -> bool {
        self.change_resolution && !self.screen_area.is_active()
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ResolutionProfile {
    Desktop,
    Gaming,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PendingResolution {
    pub profile: ResolutionProfile,
    pub target: Resolution,
}

impl PendingResolution {
    pub const fn desktop(target: Resolution) -> Self {
        Self {
            profile: ResolutionProfile::Desktop,
            target,
        }
    }

    pub const fn gaming(target: Resolution) -> Self {
        Self {
            profile: ResolutionProfile::Gaming,
            target,
        }
    }

    pub const fn for_mode(gaming_mode_active: bool, target: Resolution) -> Self {
        if gaming_mode_active {
            Self::gaming(target)
        } else {
            Self::desktop(target)
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DriverRestore {
    pub monitor_id: String,
    pub mode: Mode,
}

/// How the desktop looked before Gaming Mode changed it. Each part is only read
/// when that action is on. A missing part (state saved by an older release)
/// restores the way older releases did: icons shown and the picture enabled.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct DesktopLook {
    pub icons_visible: Option<bool>,
    /// Off when the desktop was already a solid colour.
    pub wallpaper_enabled: Option<bool>,
    /// The solid background colour as a Win32 `COLORREF` (0x00BBGGRR).
    pub background_color: Option<u32>,
}

impl DesktopLook {
    pub fn icons_to_restore(self) -> bool {
        self.icons_visible.unwrap_or(true)
    }

    pub fn wallpaper_to_restore(self) -> bool {
        self.wallpaper_enabled.unwrap_or(true)
    }
}

/// One saved game: what to launch and the settings to launch it with.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct GameProfile {
    pub exe: String,
    pub monitor_id: Option<String>,
    pub features: FeatureChoices,
    pub gaming_resolution: Option<Resolution>,
    pub gaming_output_device_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    #[serde(default = "legacy_settings_version")]
    pub settings_version: u8,
    pub gaming_mode_active: bool,
    pub profiles: Vec<GameProfile>,
    pub selected_profile: Option<usize>,
    /// The monitor Gaming Mode acts on, chosen by its stable interface path.
    pub gaming_monitor_id: Option<String>,
    pub features: FeatureChoices,
    pub active_mode_features: Option<FeatureChoices>,
    pub taskbar_auto_hide_before_activation: Option<bool>,
    pub desktop_before_activation: Option<DesktopLook>,
    pub desktop_resolution: Option<Resolution>,
    pub gaming_resolution: Option<Resolution>,
    pub gaming_output_device_id: Option<String>,
    pub output_before_activation: Option<OutputSnapshot>,
    /// Stable id of the primary monitor Gaming Mode replaced; restored on exit.
    pub primary_before_activation: Option<String>,
    pub pending_resolution: Option<PendingResolution>,
    pub driver_restore: Option<DriverRestore>,
    #[serde(default, skip_serializing, rename = "pending_resolution_target")]
    pub legacy_pending_resolution_target: Option<Resolution>,
    pub sounds_enabled: bool,
    #[serde(skip)]
    pub startup_at_login: bool,
    pub startup_minimized: bool,
    /// Puts every monitor the Screen resolution card changed back to native on quit.
    pub reset_resolution_on_quit: bool,
    /// On: Gaming Mode puts the card's displays back and applies its own
    /// resolution. Off: a display the card changed or saved keeps what the card set.
    pub gaming_overrides_screen_resolution: bool,
    /// Keep the existing on-disk key for the shared Freeze and Quit exceptions.
    pub quit_keep: Vec<String>,
    /// The game each launcher shortcut led to last time: lowercase .lnk path -> exe.
    pub shortcut_games: BTreeMap<String, String>,
    pub window_transparency: u8,
    pub tray_close_notice_acknowledged: bool,
    /// The global hotkey that leaves Gaming Mode, as typed ("Ctrl+Alt+G").
    pub restore_hotkey: String,
    /// Off by default: the hotkey also starts Gaming Mode with the selected game.
    pub hotkey_enters_gaming: bool,
}

const fn legacy_settings_version() -> u8 {
    0
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            settings_version: CURRENT_SETTINGS_VERSION,
            gaming_mode_active: false,
            profiles: Vec::new(),
            selected_profile: None,
            gaming_monitor_id: None,
            features: FeatureChoices::default(),
            active_mode_features: None,
            taskbar_auto_hide_before_activation: None,
            desktop_before_activation: None,
            desktop_resolution: None,
            gaming_resolution: None,
            gaming_output_device_id: None,
            output_before_activation: None,
            primary_before_activation: None,
            pending_resolution: None,
            driver_restore: None,
            legacy_pending_resolution_target: None,
            sounds_enabled: true,
            startup_at_login: false,
            startup_minimized: false,
            reset_resolution_on_quit: true,
            gaming_overrides_screen_resolution: true,
            quit_keep: Vec::new(),
            shortcut_games: BTreeMap::new(),
            window_transparency: 0,
            tray_close_notice_acknowledged: false,
            restore_hotkey: crate::hotkey::DEFAULT_RESTORE_HOTKEY.to_owned(),
            hotkey_enters_gaming: false,
        }
    }
}

impl Settings {
    /// A selected profile index that no longer points at a profile is cleared,
    /// so a hand-edited or truncated list cannot index out of bounds.
    pub fn sanitize(&mut self) {
        if self
            .selected_profile
            .is_some_and(|index| index >= self.profiles.len())
        {
            self.selected_profile = None;
        }
    }
}

/// The part of the settings a crash must not lose. Saved atomically on its own
/// so a half-written eframe store cannot strand the desktop in Gaming Mode.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct DurableModeState {
    pub version: u8,
    pub active: bool,
    pub active_mode_features: Option<FeatureChoices>,
    pub taskbar_auto_hide_before_activation: Option<bool>,
    pub desktop_before_activation: Option<DesktopLook>,
    pub output_before_activation: Option<OutputSnapshot>,
    pub primary_before_activation: Option<String>,
    pub pending_resolution: Option<PendingResolution>,
    pub driver_restore: Option<DriverRestore>,
    #[serde(default, skip_serializing, rename = "pending_resolution_target")]
    pub legacy_pending_resolution_target: Option<Resolution>,
}

impl Default for DurableModeState {
    fn default() -> Self {
        Self {
            version: CURRENT_MODE_STATE_VERSION,
            active: false,
            active_mode_features: None,
            taskbar_auto_hide_before_activation: None,
            desktop_before_activation: None,
            output_before_activation: None,
            primary_before_activation: None,
            pending_resolution: None,
            driver_restore: None,
            legacy_pending_resolution_target: None,
        }
    }
}

impl DurableModeState {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            version: CURRENT_MODE_STATE_VERSION,
            active: settings.gaming_mode_active,
            active_mode_features: settings.active_mode_features.clone(),
            taskbar_auto_hide_before_activation: settings.taskbar_auto_hide_before_activation,
            desktop_before_activation: settings.desktop_before_activation,
            output_before_activation: settings.output_before_activation.clone(),
            primary_before_activation: settings.primary_before_activation.clone(),
            pending_resolution: settings.pending_resolution,
            driver_restore: settings.driver_restore.clone(),
            legacy_pending_resolution_target: None,
        }
    }

    pub fn apply_to_settings(&self, settings: &mut Settings) {
        settings.gaming_mode_active = self.active;
        settings.active_mode_features = self.active_mode_features.clone();
        settings.taskbar_auto_hide_before_activation = self.taskbar_auto_hide_before_activation;
        settings.desktop_before_activation = self.desktop_before_activation;
        settings.output_before_activation = self.output_before_activation.clone();
        settings.primary_before_activation = self.primary_before_activation.clone();
        settings.pending_resolution = self.pending_resolution;
        settings.driver_restore = self.driver_restore.clone();
        settings.legacy_pending_resolution_target = None;
    }
}

/// Brings an older mode-state file up to date. `Ok(true)` means it changed
/// and should be written back. A newer version is refused, not guessed at.
pub fn migrate_durable_mode_state(state: &mut DurableModeState) -> Result<bool, String> {
    match state.version {
        // Version 0 never shipped a mode-state file, but a hand-made one with no
        // version field still reads as the current default. Treat 0 like 1.
        0 | 1 => {
            state.pending_resolution = state.pending_resolution.or_else(|| {
                state
                    .legacy_pending_resolution_target
                    .map(|target| PendingResolution::for_mode(state.active, target))
            });
            state.legacy_pending_resolution_target = None;
            state.version = CURRENT_MODE_STATE_VERSION;
            Ok(true)
        }
        CURRENT_MODE_STATE_VERSION => Ok(false),
        version => Err(format!(
            "The saved mode-state version {version} is unsupported."
        )),
    }
}

/// Why `mode-state.ron` could not be used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModeStateError {
    /// The text is not a mode state. Move it aside and start fresh.
    Corrupt(String),
    /// A newer release wrote it. Keep it untouched for that release.
    Unsupported(String),
}

/// Decodes and migrates the mode-state file. The flag says it should be saved back.
pub fn decode_mode_state(text: &str) -> Result<(DurableModeState, bool), ModeStateError> {
    let mut state: DurableModeState =
        ron::from_str(text).map_err(|error| ModeStateError::Corrupt(error.to_string()))?;
    let needs_persist =
        migrate_durable_mode_state(&mut state).map_err(ModeStateError::Unsupported)?;
    Ok((state, needs_persist))
}

pub fn encode_mode_state(state: &DurableModeState) -> Result<String, String> {
    ron::to_string(state)
        .map_err(|error| format!("Could not encode the mode recovery state: {error}"))
}

/// Brings settings saved by an older release up to date.
///
/// `legacy_taskbar_auto_hide` is only read for version 0, before the app owned
/// its mode state and the taskbar was the source of truth.
pub fn migrate_settings(settings: &mut Settings, legacy_taskbar_auto_hide: bool) {
    if settings.settings_version >= CURRENT_SETTINGS_VERSION {
        return;
    }

    if settings.settings_version == 0 {
        // Consult the taskbar exactly once while migrating so an in-progress
        // Gaming session remains recoverable after upgrading.
        settings.gaming_mode_active = legacy_taskbar_auto_hide;
        if settings.gaming_mode_active {
            if settings.active_mode_features.is_none() {
                settings.active_mode_features = Some(settings.features.clone());
            }
            if settings.features.taskbar_auto_hide {
                // The legacy app always restored auto-hide to off.
                settings.taskbar_auto_hide_before_activation = Some(false);
            }
        } else {
            settings.active_mode_features = None;
            settings.taskbar_auto_hide_before_activation = None;
        }
    }

    if settings.settings_version < 2 {
        settings.pending_resolution = settings.pending_resolution.or_else(|| {
            settings
                .legacy_pending_resolution_target
                .map(|target| PendingResolution::for_mode(settings.gaming_mode_active, target))
        });
        settings.legacy_pending_resolution_target = None;
    }
    settings.settings_version = CURRENT_SETTINGS_VERSION;
}

/// The settings read from eframe's store.
#[derive(Debug)]
pub struct LoadedSettings {
    pub settings: Settings,
    /// The stored text did not decode. The caller keeps a copy before the next
    /// save replaces it, and tells the user their settings were reset.
    pub corrupt: Option<String>,
}

/// Decodes the stored settings. Nothing stored means a first start; text that
/// does not decode is reported instead of silently becoming the defaults.
pub fn decode_settings(stored: Option<&str>) -> LoadedSettings {
    let Some(text) = stored else {
        return LoadedSettings {
            settings: Settings::default(),
            corrupt: None,
        };
    };
    match ron::from_str::<Settings>(text) {
        Ok(mut settings) => {
            settings.sanitize();
            LoadedSettings {
                settings,
                corrupt: None,
            }
        }
        Err(error) => LoadedSettings {
            settings: Settings::default(),
            corrupt: Some(error.to_string()),
        },
    }
}

/// Shortcuts are remembered by lowercase path: Windows paths ignore case.
pub fn shortcut_key(path: &str) -> String {
    path.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Placement;

    #[test]
    fn defaults_are_the_current_version_and_safe() {
        let settings = Settings::default();
        assert_eq!(settings.settings_version, CURRENT_SETTINGS_VERSION);
        assert!(!settings.gaming_mode_active);
        assert!(settings.sounds_enabled);
        assert!(settings.reset_resolution_on_quit);
        assert!(settings.features.change_resolution);
        assert!(!settings.features.change_output_device);
        assert!(!settings.features.auto_freeze);
        assert!(settings.features.taskbar_auto_hide);
        assert!(settings.gaming_output_device_id.is_none());
        assert!(!settings.features.performance_power_on_ac);
        assert!(!settings.startup_at_login);
        assert!(!settings.startup_minimized);
        assert_eq!(settings.window_transparency, 0);
    }

    #[test]
    fn settings_saved_before_the_hotkey_setting_use_ctrl_alt_g() {
        let loaded = decode_settings(Some("(settings_version:2)"));
        assert_eq!(loaded.settings.restore_hotkey, "Ctrl+Alt+G");
        assert!(!loaded.settings.hotkey_enters_gaming);
        let custom = decode_settings(Some(r#"(settings_version:2,restore_hotkey:"Alt+F10")"#));
        assert_eq!(custom.settings.restore_hotkey, "Alt+F10");
    }

    #[test]
    fn an_empty_stored_struct_is_legacy_with_default_choices() {
        let loaded = decode_settings(Some("()"));
        assert!(loaded.corrupt.is_none());
        assert_eq!(loaded.settings.settings_version, 0);
        assert!(loaded.settings.features.taskbar_auto_hide);
    }

    #[test]
    fn a_current_desktop_state_ignores_the_taskbar() {
        let mut settings = Settings::default();
        migrate_settings(&mut settings, true);
        assert!(!settings.gaming_mode_active);
        assert!(settings.active_mode_features.is_none());
    }

    #[test]
    fn legacy_desktop_pending_resolution_is_typed_as_desktop() {
        let mut settings: Settings = ron::from_str(
            "(settings_version:1,gaming_mode_active:false,pending_resolution_target:Some((width:3440,height:1440)))",
        )
        .unwrap();
        migrate_settings(&mut settings, true);
        assert_eq!(
            settings.pending_resolution,
            Some(PendingResolution::desktop(Resolution::new(3440, 1440)))
        );
    }

    #[test]
    fn keep_lists_survive_and_the_retired_quit_force_is_dropped() {
        let settings: Settings = ron::from_str(
            r#"(settings_version:2,quit_keep:["C:/Discord.exe"],quit_force:"Discord")"#,
        )
        .unwrap();
        assert_eq!(settings.quit_keep, ["C:/Discord.exe"]);
        assert!(!ron::to_string(&settings).unwrap().contains("quit_force"));
    }

    #[test]
    fn settings_without_a_version_are_detected_as_legacy() {
        let settings: Settings = ron::from_str("(gaming_mode_active:false)").unwrap();
        assert_eq!(settings.settings_version, 0);
    }

    #[test]
    fn legacy_gaming_mode_migrates_from_the_taskbar_once() {
        let mut settings = Settings {
            settings_version: 0,
            ..Settings::default()
        };
        migrate_settings(&mut settings, true);
        assert!(settings.gaming_mode_active);
        assert_eq!(
            settings.active_mode_features,
            Some(FeatureChoices::default())
        );
        assert_eq!(settings.taskbar_auto_hide_before_activation, Some(false));
        assert_eq!(settings.settings_version, CURRENT_SETTINGS_VERSION);

        // Already current: the taskbar is no longer consulted.
        migrate_settings(&mut settings, false);
        assert!(settings.gaming_mode_active);
    }

    #[test]
    fn legacy_desktop_mode_drops_a_stale_action_snapshot() {
        let mut settings = Settings {
            settings_version: 0,
            gaming_mode_active: true,
            active_mode_features: Some(FeatureChoices::default()),
            taskbar_auto_hide_before_activation: Some(true),
            ..Settings::default()
        };
        migrate_settings(&mut settings, false);
        assert!(!settings.gaming_mode_active);
        assert!(settings.active_mode_features.is_none());
        assert!(settings.taskbar_auto_hide_before_activation.is_none());
    }

    #[test]
    fn legacy_gaming_without_auto_hide_does_not_invent_a_taskbar_snapshot() {
        let mut settings = Settings {
            settings_version: 0,
            ..Settings::default()
        };
        settings.features.taskbar_auto_hide = false;
        migrate_settings(&mut settings, true);
        assert!(settings.taskbar_auto_hide_before_activation.is_none());
    }

    #[test]
    fn legacy_pending_resolution_is_typed_from_the_persisted_mode() {
        let mut settings: Settings = ron::from_str(
            "(settings_version:1,gaming_mode_active:true,pending_resolution_target:Some((width:3440,height:1440)))",
        )
        .unwrap();
        migrate_settings(&mut settings, false);
        assert_eq!(
            settings.pending_resolution,
            Some(PendingResolution::gaming(Resolution::new(3440, 1440)))
        );
        assert!(settings.legacy_pending_resolution_target.is_none());
        assert_eq!(settings.settings_version, CURRENT_SETTINGS_VERSION);
    }

    #[test]
    fn a_typed_pending_resolution_wins_over_the_legacy_field() {
        let mut settings: Settings = ron::from_str(
            "(settings_version:1,pending_resolution:Some((profile:Desktop,target:(width:1920,height:1080))),pending_resolution_target:Some((width:3440,height:1440)))",
        )
        .unwrap();
        migrate_settings(&mut settings, false);
        assert_eq!(
            settings.pending_resolution,
            Some(PendingResolution::desktop(Resolution::new(1920, 1080)))
        );
    }

    #[test]
    fn the_legacy_field_is_never_written_back() {
        let settings = Settings {
            legacy_pending_resolution_target: Some(Resolution::new(1, 1)),
            ..Settings::default()
        };
        let text = ron::to_string(&settings).unwrap();
        assert!(!text.contains("pending_resolution_target"));
        assert!(!text.contains("startup_at_login"));
    }

    #[test]
    fn a_newer_settings_version_is_left_alone() {
        let mut settings: Settings =
            ron::from_str("(settings_version:9,gaming_mode_active:true,future_field:3)").unwrap();
        migrate_settings(&mut settings, false);
        assert_eq!(settings.settings_version, 9);
        assert!(settings.gaming_mode_active);
    }

    #[test]
    fn saved_feature_choices_missing_new_fields_take_their_defaults() {
        let settings: Settings = ron::from_str(
            "(settings_version:2,features:(taskbar_auto_hide:false,desktop_icons:false,desktop_background:false,minimize_all_windows:false))",
        )
        .unwrap();
        assert!(settings.features.change_resolution);
        assert!(!settings.features.taskbar_auto_hide);
        assert!(settings.features.boost_performance);
    }

    #[test]
    fn retired_settings_fields_are_ignored() {
        let settings: Settings =
            ron::from_str("(settings_version:2,features:(boost_apps:true,single_display:true))")
                .unwrap();
        assert!(settings.features.single_display);
    }

    #[test]
    fn settings_round_trip_with_profiles_and_shortcuts() {
        let mut settings = Settings::default();
        settings.profiles.push(GameProfile {
            exe: r"D:\Games\game.exe".to_owned(),
            monitor_id: Some(r"\\?\DISPLAY#ABC".to_owned()),
            gaming_resolution: Some(Resolution::new(2560, 1440)),
            ..GameProfile::default()
        });
        settings.selected_profile = Some(0);
        settings.shortcut_games.insert(
            shortcut_key(r" C:\Game.LNK "),
            r"D:\Games\game.exe".to_owned(),
        );
        settings.features.screen_area.placement = Placement::Top;
        let text = ron::to_string(&settings).unwrap();
        let loaded = decode_settings(Some(&text));
        assert!(loaded.corrupt.is_none());
        assert_eq!(loaded.settings.profiles, settings.profiles);
        assert_eq!(loaded.settings.selected_profile, Some(0));
        assert_eq!(
            loaded
                .settings
                .shortcut_games
                .get(r"c:\game.lnk")
                .map(String::as_str),
            Some(r"D:\Games\game.exe")
        );
        assert_eq!(
            loaded.settings.features.screen_area.placement,
            Placement::Top
        );
    }

    #[test]
    fn first_start_is_not_reported_as_corrupt() {
        let loaded = decode_settings(None);
        assert!(loaded.corrupt.is_none());
        assert_eq!(loaded.settings.settings_version, CURRENT_SETTINGS_VERSION);
    }

    #[test]
    fn corrupt_settings_are_reported_and_fall_back_to_defaults() {
        for text in [
            "",
            "(settings_version:2,profiles:[(exe:",
            "not ron at all",
            "(window_transparency:999)",
        ] {
            let loaded = decode_settings(Some(text));
            assert!(loaded.corrupt.is_some(), "{text:?} should be corrupt");
            assert!(loaded.settings.profiles.is_empty());
        }
    }

    #[test]
    fn a_selected_profile_past_the_list_is_cleared() {
        let loaded = decode_settings(Some(
            r#"(settings_version:2,profiles:[(exe:"a.exe")],selected_profile:Some(4))"#,
        ));
        assert_eq!(loaded.settings.selected_profile, None);
        let kept = decode_settings(Some(
            r#"(settings_version:2,profiles:[(exe:"a.exe")],selected_profile:Some(0))"#,
        ));
        assert_eq!(kept.settings.selected_profile, Some(0));
    }

    #[test]
    fn mode_state_round_trips_and_needs_no_rewrite() {
        let settings = Settings {
            gaming_mode_active: true,
            active_mode_features: Some(FeatureChoices::default()),
            taskbar_auto_hide_before_activation: Some(false),
            primary_before_activation: Some("primary".to_owned()),
            output_before_activation: Some(OutputSnapshot {
                console: "a".to_owned(),
                multimedia: "b".to_owned(),
                communications: "c".to_owned(),
            }),
            driver_restore: Some(DriverRestore {
                monitor_id: "id".to_owned(),
                mode: Mode {
                    resolution: Resolution::new(3440, 1440),
                    refresh: 175,
                },
            }),
            pending_resolution: Some(PendingResolution::desktop(Resolution::new(3440, 1440))),
            ..Settings::default()
        };
        let text = encode_mode_state(&DurableModeState::from_settings(&settings)).unwrap();
        let (state, needs_persist) = decode_mode_state(&text).unwrap();
        assert!(!needs_persist);
        let mut restored = Settings::default();
        state.apply_to_settings(&mut restored);
        assert!(restored.gaming_mode_active);
        assert_eq!(restored.active_mode_features, settings.active_mode_features);
        assert_eq!(
            restored.primary_before_activation.as_deref(),
            Some("primary")
        );
        assert_eq!(
            restored.output_before_activation,
            settings.output_before_activation
        );
        assert_eq!(restored.driver_restore, settings.driver_restore);
        assert_eq!(restored.pending_resolution, settings.pending_resolution);
        assert_eq!(restored.taskbar_auto_hide_before_activation, Some(false));
    }

    #[test]
    fn version_one_mode_state_migrates_its_pending_resolution() {
        let (state, needs_persist) = decode_mode_state(
            "(version:1,active:true,pending_resolution_target:Some((width:2560,height:1440)))",
        )
        .unwrap();
        assert!(needs_persist);
        assert_eq!(state.version, CURRENT_MODE_STATE_VERSION);
        assert_eq!(
            state.pending_resolution,
            Some(PendingResolution::gaming(Resolution::new(2560, 1440)))
        );
        assert!(state.legacy_pending_resolution_target.is_none());
    }

    #[test]
    fn a_mode_state_without_a_version_reads_as_current() {
        let (state, needs_persist) = decode_mode_state("(active:true)").unwrap();
        assert!(state.active);
        assert!(!needs_persist);
    }

    #[test]
    fn version_zero_mode_state_is_migrated_not_refused() {
        let (state, needs_persist) = decode_mode_state("(version:0,active:false)").unwrap();
        assert!(needs_persist);
        assert_eq!(state.version, CURRENT_MODE_STATE_VERSION);
    }

    #[test]
    fn a_newer_mode_state_is_refused_but_not_called_corrupt() {
        assert!(matches!(
            decode_mode_state("(version:3,active:true)"),
            Err(ModeStateError::Unsupported(_))
        ));
    }

    #[test]
    fn broken_mode_state_text_is_corrupt() {
        for text in ["", "(version:2,active:tru", "(active:5)", "\0\0\0"] {
            assert!(
                matches!(decode_mode_state(text), Err(ModeStateError::Corrupt(_))),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_desktop_look_survives_a_crash_and_old_files_restore_as_before() {
        let look = DesktopLook {
            icons_visible: Some(false),
            wallpaper_enabled: Some(false),
            background_color: Some(0x0030_2010),
        };
        let settings = Settings {
            gaming_mode_active: true,
            desktop_before_activation: Some(look),
            ..Settings::default()
        };
        let text = encode_mode_state(&DurableModeState::from_settings(&settings)).unwrap();
        let (state, _) = decode_mode_state(&text).unwrap();
        assert_eq!(state.desktop_before_activation, Some(look));
        assert!(!look.icons_to_restore());
        assert!(!look.wallpaper_to_restore());

        // Written before this field existed: icons shown, picture enabled.
        let (old, _) = decode_mode_state("(version:2,active:true)").unwrap();
        let old = old.desktop_before_activation.unwrap_or_default();
        assert!(old.icons_to_restore());
        assert!(old.wallpaper_to_restore());
        assert_eq!(old.background_color, None);
    }

    #[test]
    fn only_the_area_or_the_driver_changes_the_resolution() {
        let mut features = FeatureChoices::default();
        assert!(features.changes_driver_resolution());
        assert!(!features.uses_area());
        features.screen_area.placement = Placement::Center;
        assert!(features.uses_area());
        assert!(!features.changes_driver_resolution());
        features.change_resolution = false;
        assert!(!features.uses_area());
        assert!(!features.changes_driver_resolution());
    }
}

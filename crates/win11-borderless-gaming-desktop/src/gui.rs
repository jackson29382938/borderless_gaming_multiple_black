use std::{
    collections::HashSet,
    error::Error,
    fs::{self, OpenOptions},
    io::Write as _,
    os::windows::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin,
    RichText, Stroke, StrokeKind, TextStyle, Vec2, WidgetInfo, WidgetType,
};
use raw_window_handle::RawWindowHandle;
use tray_icon::{
    Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{CheckMenuItem, ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use windows::{
    Win32::{
        Foundation::HWND,
        Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
        UI::WindowsAndMessaging::{
            HMENU, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SetMenuDefaultItem, SetWindowPos,
        },
    },
    core::PCWSTR,
};

use crate::sound;
use crate::{
    app::{self, ToggleOptions},
    area,
    audio::{self, OutputDevice},
    behavior, boost,
    display::{self, ChangeOutcome, DisplayError, Resolution},
    game, hotkey, layout, perf,
};
use bgd_logic::settings::{
    CURRENT_SETTINGS_VERSION, DriverRestore, DurableModeState, FeatureChoices, GameProfile,
    ModeStateError, PendingResolution, ResolutionProfile, Settings, decode_mode_state,
    encode_mode_state, migrate_settings, shortcut_key,
};

const APP_ID: &str = "win11-borderless-gaming-desktop";
const APP_TITLE: &str = "Borderless Gaming Desktop";
const APP_VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const STORAGE_KEY: &str = "gui-settings";
const MODE_STATE_FILE_NAME: &str = "mode-state.ron";
const MODE_STATE_TEMP_FILE_NAME: &str = "mode-state.tmp";
const SWITCHING_FILE: &str = "switching.txt";
const CORRUPT_SETTINGS_FILE: &str = "gui-settings.bad.ron";
const EFRAME_WINDOW_STORAGE_KEY: &str = "window";
const EFRAME_MEMORY_STORAGE_KEY: &str = "egui";
const MODE_BUTTON_CLICK_ANIMATION_SECONDS: f64 = 0.16;
const TRAY_BLINK_HALF_PERIOD_SECONDS: f64 = 0.5;
const FIXED_SIZE_SETTLE_PASSES: u8 = 20;
// How long a standalone resolution change waits for Keep before undoing itself.
const RESOLUTION_TRIAL: Duration = Duration::from_secs(15);
// Names Gaming Mode's screen-area covers; the Screen resolution card uses one per monitor.
const GAMING_AREA_KEY: &str = "gaming";
// Two columns of 440 under the mode button: the 24 side margins, the columns and
// the 10 default gap between them.
const WINDOW_WIDTH: f32 = 938.0;
const MAIN_BOTTOM_INSET: i8 = 12;
// The 32 top margin, the mode button and its gaps, the taller column (the
// profile and game options, or the other-apps, Screen resolution and
// Application behavior cards, about 690), `MAIN_BOTTOM_INSET` and a pixel for
// the last card's border. Each column scrolls on its own when it runs taller,
// like the custom screen-area editor.
const WINDOW_HEIGHT: f32 = 820.0;
const TRANSPARENCY_CONTROL_HEIGHT: f32 = 66.0;
const TRAY_OPEN_MENU_POSITION: u32 = 0;
// The tray menu is Open, a separator, then the saved games.
const TRAY_PROFILE_MENU_POSITION: usize = 2;
const TRAY_PROFILE_ID_PREFIX: &str = "profile:";
const TRAY_NO_PROFILES_ID: &str = "no-profiles";
const WINDOW_SIZE: [f32; 2] = [WINDOW_WIDTH, WINDOW_HEIGHT];

const BACKGROUND: Color32 = Color32::from_rgb(12, 15, 22);
const CARD: Color32 = Color32::from_rgb(22, 27, 38);
const CARD_BORDER: Color32 = Color32::from_rgb(45, 54, 72);
const TEXT_MUTED: Color32 = Color32::from_rgb(151, 161, 180);
const ACCENT: Color32 = Color32::from_rgb(112, 98, 255);
const ACCENT_HOVER: Color32 = Color32::from_rgb(130, 117, 255);

pub fn run() -> eframe::Result {
    let mut viewport = fixed_viewport(egui::ViewportBuilder::default().with_app_id(APP_ID));
    let start_minimized =
        std::env::args_os().any(|argument| argument == behavior::START_MINIMIZED_ARGUMENT);

    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        centered: true,
        // App settings are persisted explicitly. Native geometry never is.
        persist_window: false,
        // Eframe loads legacy geometry even when `persist_window` is false. This
        // late hook runs after that load and overwrites every mutable size flag.
        window_builder: Some(Box::new(fixed_viewport)),
        ..Default::default()
    };

    eframe::run_native(
        APP_TITLE,
        native_options,
        Box::new(move |creation_context| {
            Ok(Box::new(GuiApp::new(creation_context, start_minimized)?))
        }),
    )
}

fn fixed_viewport(mut viewport: egui::ViewportBuilder) -> egui::ViewportBuilder {
    let fixed_size = Vec2::from(WINDOW_SIZE);

    // Eframe centers using the restored size before invoking `window_builder`.
    // Correct that position by the size delta while replacing stale geometry.
    if let (Some(position), Some(restored_size)) = (viewport.position, viewport.inner_size) {
        viewport.position = Some(position + (restored_size - fixed_size) * 0.5);
    }

    viewport
        .with_inner_size(fixed_size)
        .with_min_inner_size(fixed_size)
        .with_max_inner_size(fixed_size)
        .with_clamp_size_to_monitor_size(false)
        .with_fullscreen(false)
        .with_maximized(false)
        .with_decorations(false)
        .with_taskbar(true)
        .with_resizable(false)
        .with_maximize_button(false)
}

fn window_icon() -> Option<egui::IconData> {
    let image = decode_png(include_bytes!("../assets/runtime/app.png")).ok()?;
    let (width, height) = image.dimensions();

    Some(egui::IconData {
        rgba: image.into_raw(),
        width,
        height,
    })
}

/// Win32-side helpers for the saved choices; the data lives in `bgd_logic`.
trait FeatureChoicesExt {
    fn toggle_options(&self) -> ToggleOptions;
    /// The monitor whose windows and apps are touched; `None` means all of them.
    fn scope(&self, monitor: Option<&display::Monitor>) -> Option<display::Bounds>;
}

impl FeatureChoicesExt for FeatureChoices {
    fn toggle_options(&self) -> ToggleOptions {
        ToggleOptions {
            taskbar_auto_hide: self.taskbar_auto_hide,
            desktop_icons: self.desktop_icons,
            desktop_background: self.desktop_background,
        }
    }

    fn scope(&self, monitor: Option<&display::Monitor>) -> Option<display::Bounds> {
        monitor
            .filter(|_| self.single_display)
            .map(|monitor| monitor.bounds)
    }
}

// ponytail: profiles have no stored name; the exe's file name labels them.
fn profile_label(profile: &GameProfile, index: usize) -> String {
    Path::new(&profile.exe).file_stem().map_or_else(
        || format!("Profile {}", index + 1),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

/// A small crash-recovery file next to the mode state; its directory is created.
/// Present from the start of a mode switch until it returns. A crash skips
/// the destructor, so the next start can finish restoring the desktop.
struct SwitchMark(Option<PathBuf>);

impl SwitchMark {
    fn arm() -> Self {
        let path = recovery_file(SWITCHING_FILE);
        match &path {
            Some(path) => {
                if let Err(error) = fs::write(path, "1\n") {
                    crate::journal::error(&format!(
                        "Could not write the switch marker {}: {error}",
                        path.display()
                    ));
                }
            }
            None => {
                crate::journal::error("Could not create the recovery folder for the switch marker.")
            }
        }
        Self(path)
    }
}

impl Drop for SwitchMark {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn switch_marker_present() -> bool {
    recovery_file(SWITCHING_FILE).is_some_and(|path| path.is_file())
}

fn clear_switch_marker() {
    if let Some(path) = recovery_file(SWITCHING_FILE) {
        let _ = fs::remove_file(path);
    }
}

pub(crate) fn recovery_file(name: &str) -> Option<PathBuf> {
    let directory = eframe::storage_dir(APP_ID)?;
    fs::create_dir_all(&directory).ok()?;
    Some(directory.join(name))
}

fn mode_state_paths() -> Result<(PathBuf, PathBuf), String> {
    let directory = eframe::storage_dir(APP_ID)
        .ok_or_else(|| "Windows did not provide an application-data directory.".to_owned())?;
    fs::create_dir_all(&directory).map_err(|error| {
        format!(
            "Could not create the mode-state directory {}: {error}",
            directory.display()
        )
    })?;
    Ok((
        directory.join(MODE_STATE_FILE_NAME),
        directory.join(MODE_STATE_TEMP_FILE_NAME),
    ))
}

fn load_durable_mode_state() -> Result<Option<(DurableModeState, bool)>, String> {
    let (path, _) = mode_state_paths()?;
    load_durable_mode_state_at(&path)
}

fn load_durable_mode_state_at(path: &Path) -> Result<Option<(DurableModeState, bool)>, String> {
    let serialized = match fs::read_to_string(path) {
        Ok(serialized) => serialized,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "Could not read the saved mode state {}: {error}",
                path.display()
            ));
        }
    };
    match decode_mode_state(&serialized) {
        Ok(loaded) => Ok(Some(loaded)),
        Err(ModeStateError::Corrupt(error)) => {
            let bad = bgd_logic::quarantine_path(path);
            let _ = fs::rename(path, &bad);
            Err(format!(
                "Could not decode the saved mode state {} (kept as {}): {error}",
                path.display(),
                bad.display()
            ))
        }
        Err(ModeStateError::Unsupported(error)) => Err(error),
    }
}

fn save_durable_mode_state(state: &DurableModeState) -> Result<(), String> {
    let (path, temporary_path) = mode_state_paths()?;
    save_durable_mode_state_at(&path, &temporary_path, state)
}

fn save_durable_mode_state_at(
    path: &Path,
    temporary_path: &Path,
    state: &DurableModeState,
) -> Result<(), String> {
    let serialized = encode_mode_state(state)?;
    write_recovery_at(path, temporary_path, &serialized)
}

pub(crate) fn write_recovery(path: &Path, contents: &str) -> Result<(), String> {
    write_recovery_at(path, &path.with_extension("tmp"), contents)
}

fn write_recovery_at(path: &Path, temporary_path: &Path, contents: &str) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(temporary_path)
        .map_err(|error| {
            format!(
                "Could not open the temporary mode-state file {}: {error}",
                temporary_path.display()
            )
        })?;
    file.write_all(contents.as_bytes()).map_err(|error| {
        format!(
            "Could not write the temporary mode-state file {}: {error}",
            temporary_path.display()
        )
    })?;
    file.sync_all().map_err(|error| {
        format!(
            "Could not synchronize the temporary mode-state file {}: {error}",
            temporary_path.display()
        )
    })?;
    drop(file);

    let temporary_wide = wide_path(temporary_path);
    let destination_wide = wide_path(path);
    unsafe {
        MoveFileExW(
            PCWSTR(temporary_wide.as_ptr()),
            PCWSTR(destination_wide.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| {
        format!(
            "Could not commit the mode-state file {}: {error}",
            path.display()
        )
    })
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TrayCommand {
    Open,
    ToggleMode,
    ActivateModeWithoutResolution,
    /// Select the saved game at this index and activate Gaming Mode with it.
    Profile(usize),
    Taskbar,
    Quit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ModeVisualState {
    Desktop,
    EnterPressed,
    Activating,
    Gaming,
    RestorePressed,
    Restoring,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ModeTransitionState {
    EnterPressed(f64),
    ApplyingGaming(f64),
    RestorePressed(f64),
    ApplyingDesktop(f64),
}

impl ModeTransitionState {
    fn started_at(self) -> f64 {
        match self {
            Self::EnterPressed(started_at)
            | Self::ApplyingGaming(started_at)
            | Self::RestorePressed(started_at)
            | Self::ApplyingDesktop(started_at) => started_at,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TrayIconState {
    Desktop,
    ActivatingBright,
    ActivatingDim,
    Gaming,
}

struct TrayMenuItems {
    menu: Menu,
    profiles: Vec<CheckMenuItem>,
    mode: MenuItem,
    mode_without_resolution: MenuItem,
    taskbar: MenuItem,
}

#[derive(Clone, Copy)]
enum AnimatedButtonTone {
    Primary,
    Secondary,
}

#[derive(Default)]
struct DisplayPicker {
    monitors: Vec<display::Monitor>,
    resolutions: Vec<Resolution>,
    available_resolutions: Vec<Resolution>,
    native: Option<Resolution>,
}

/// The "Screen resolution" card: in Desktop Mode, without a game, it changes the
/// monitors picked in its own selector one after another, each by a driver
/// resolution or a positioned screen area, and puts them all back to native.
#[derive(Default)]
struct ResolutionTool {
    /// The monitor being edited; the first one when unset or unplugged.
    monitor_id: Option<String>,
    current: Option<display::Mode>,
    resolution: Option<Resolution>,
    /// `None` lets Windows choose the refresh rate.
    refresh: Option<u32>,
    refresh_rates: Vec<u32>,
    resolutions: Vec<Resolution>,
    native: Option<Resolution>,
    /// The edited monitor's area. Inactive means a plain driver resolution change.
    area: area::ScreenArea,
    touched: Vec<Touched>,
    /// Monitors whose kept resolution was saved: Windows keeps it, so they are
    /// no longer in `touched` and are not reset on quit.
    saved: Vec<String>,
    trial: Option<ResolutionTrial>,
}

/// A monitor the card changed: what to return to and the area it holds now.
#[derive(Clone)]
struct Touched {
    id: String,
    device: String,
    /// The mode before the card's first change.
    original: display::Mode,
    area: area::ScreenArea,
}

/// A change waiting for Keep; Revert (or the timeout) puts the monitor back to
/// `mode` and `before`.
struct ResolutionTrial {
    id: String,
    device: String,
    mode: display::Mode,
    before: Option<Touched>,
    expires: Instant,
}

impl ResolutionTool {
    fn select(&mut self, device: Option<&str>, resolution: Resolution) {
        self.resolution = Some(resolution);
        self.refresh_rates = display::refresh_rates(device, resolution);
        // Keep the live rate when the new resolution offers it, else let Windows pick.
        self.refresh = self
            .current
            .map(|mode| mode.refresh)
            .filter(|refresh| self.refresh_rates.contains(refresh));
    }

    fn differs_from_current(&self) -> bool {
        self.resolution
            .zip(self.current)
            .is_some_and(|(resolution, current)| mode_differs(current, resolution, self.refresh))
    }

    /// The area the edited monitor holds now; inactive when it was never changed.
    fn applied_area(&self) -> area::ScreenArea {
        self.monitor_id
            .as_deref()
            .and_then(|id| self.touched(id))
            .map_or_else(area::ScreenArea::default, |entry| entry.area)
    }

    /// Starts the draft from what the edited monitor holds, e.g. after switching to it.
    fn load_area(&mut self) {
        self.area = self.applied_area();
    }

    /// Whether Apply would change anything, given the area the monitor holds now.
    fn has_pending_change(&self, applied: area::ScreenArea) -> bool {
        if self.area.is_active() {
            self.area != applied
        } else {
            applied.is_active() || self.differs_from_current()
        }
    }

    fn touched(&self, id: &str) -> Option<&Touched> {
        self.touched.iter().find(|entry| entry.id == id)
    }

    fn upsert(&mut self, entry: Touched) {
        match self.touched.iter_mut().find(|held| held.id == entry.id) {
            Some(held) => *held = entry,
            None => self.touched.push(entry),
        }
    }

    /// Whether any changed monitor holds covers the app window must stay above.
    fn holds_covers(&self) -> bool {
        self.touched.iter().any(|entry| entry.area.is_active())
    }

    /// Whether Save has anything to make permanent: a driver change, kept or on trial.
    fn has_saveable(&self) -> bool {
        self.touched.iter().any(|entry| !entry.area.is_active())
    }

    /// Stops tracking the driver changes, so quitting and Reset leave them in
    /// place. Black covers only exist while the app runs, so they stay tracked.
    fn save(&mut self) {
        let (kept, saved): (Vec<_>, Vec<_>) = std::mem::take(&mut self.touched)
            .into_iter()
            .partition(|entry| entry.area.is_active());
        self.touched = kept;
        for entry in saved {
            if !self.saved.contains(&entry.id) {
                self.saved.push(entry.id);
            }
        }
    }
}

/// Whether picking `resolution` and `refresh` (`None`: any) would change `current`.
fn mode_differs(current: display::Mode, resolution: Resolution, refresh: Option<u32>) -> bool {
    resolution != current.resolution || refresh.is_some_and(|refresh| refresh != current.refresh)
}

fn tool_area_key(id: &str) -> String {
    format!("tool:{id}")
}

/// Puts a monitor's covers on `area`, relative to the monitor's bounds as they
/// are now; an inactive area removes them.
/// Why "Make primary" is unavailable, `None` when it can run. Gaming Mode owns
/// the primary display (and remembers the one to give back), so it is off there.
fn primary_switch_blocker(editable: bool, is_primary: bool, trial: bool) -> Option<&'static str> {
    if !editable {
        Some(
            "Unavailable while Gaming Mode is active or switching: it manages the primary display itself.",
        )
    } else if is_primary {
        Some("This display is already the primary display.")
    } else if trial {
        Some("Keep or Revert the pending resolution change first.")
    } else {
        None
    }
}

fn set_tool_area(id: &str, area: area::ScreenArea) -> Result<(), String> {
    let key = tool_area_key(id);
    if !area.is_active() {
        area::release_key(&key);
        return Ok(());
    }
    let monitor = display::monitors()
        .into_iter()
        .find(|monitor| monitor.id == id)
        .ok_or_else(|| "The monitor is no longer connected.".to_owned())?;
    area::apply(&key, monitor.bounds, area.bounds(monitor.bounds))
}

/// Native resolution (the original one when Windows reports none), with the
/// original refresh rate kept only when that mode already was the target.
fn reset_target(original: display::Mode, native: Option<Resolution>) -> (Resolution, Option<u32>) {
    let target = native.unwrap_or(original.resolution);
    (
        target,
        (target == original.resolution).then_some(original.refresh),
    )
}

/// Takes the covers off one monitor and returns it to native.
fn reset_monitor(entry: &Touched) -> Result<(), String> {
    area::release_key(&tool_area_key(&entry.id));
    let device = Some(entry.device.as_str());
    let (target, refresh) = reset_target(entry.original, display::native_resolution(device).ok());
    match display::resolution(device) {
        Ok(live) if live == target => Ok(()),
        _ => change_mode(device, target, refresh),
    }
}

#[derive(Default)]
struct AudioPicker {
    devices: Vec<OutputDevice>,
}

impl AudioPicker {
    fn load(&mut self) -> Result<(), String> {
        self.devices = audio::output_devices()?;
        Ok(())
    }
}

fn decode_png(bytes: &[u8]) -> Result<image::RgbaImage, image::ImageError> {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map(image::DynamicImage::into_rgba8)
}

impl DisplayPicker {
    fn load(&mut self, settings: &mut Settings) -> Result<(), DisplayError> {
        self.resolutions.clear();
        self.available_resolutions.clear();
        self.native = None;
        self.monitors = display::monitors();

        let device = resolve_monitor(&self.monitors, settings.gaming_monitor_id.as_deref())
            .map(|monitor| monitor.device.as_str());
        let current = display::resolution(device)?;
        let (mut resolutions, native) = offered_resolutions(device, current)?;

        let default = if resolution_is_allowed(current, native) {
            current
        } else {
            native
                .or_else(|| resolutions.first().copied())
                .ok_or(DisplayError::NoResolutions)?
        };

        self.available_resolutions = resolutions.clone();
        self.native = native;
        initialize_profile(&mut settings.desktop_resolution, default);
        // A new profile aims for the monitor's maximum, which is its native mode.
        initialize_profile(&mut settings.gaming_resolution, native.unwrap_or(default));
        // Desktop resolution is a hidden first-start restore point. Keep it
        // intact across temporary monitor, dock, and Remote Desktop changes.
        replace_disallowed_profile(&mut settings.gaming_resolution, default, native);

        // Preserve a Gaming profile that is temporarily unavailable (for
        // example under Remote Desktop or while another monitor is connected).
        // It remains visible but disabled instead of being overwritten on save.
        if let Some(resolution) = settings.gaming_resolution
            && resolution_is_allowed(resolution, native)
            && !resolutions.contains(&resolution)
        {
            resolutions.push(resolution);
        }
        display::sort_resolutions_descending(&mut resolutions);
        resolutions.dedup();
        self.resolutions = resolutions;
        Ok(())
    }
}

/// The resolutions worth offering for a monitor: the allowed ones, largest
/// first, always including its live mode and its native one.
fn offered_resolutions(
    device: Option<&str>,
    current: Resolution,
) -> Result<(Vec<Resolution>, Option<Resolution>), DisplayError> {
    let mut resolutions = display::resolutions(device)?;
    let native = display::native_resolution(device).ok();
    resolutions.retain(|resolution| resolution_is_allowed(*resolution, native));
    for resolution in [Some(current), native].into_iter().flatten() {
        if resolution_is_allowed(resolution, native) && !resolutions.contains(&resolution) {
            resolutions.push(resolution);
        }
    }
    display::sort_resolutions_descending(&mut resolutions);
    resolutions.dedup();
    Ok((resolutions, native))
}

/// The monitor with this id, else the primary one (listed first).
fn resolve_monitor<'a>(
    monitors: &'a [display::Monitor],
    id: Option<&str>,
) -> Option<&'a display::Monitor> {
    bgd_logic::pick_by_id(monitors, id, |monitor| monitor.id.as_str())
}

fn resolution_is_allowed(resolution: Resolution, native: Option<Resolution>) -> bool {
    native.is_none_or(|native| resolution.height <= native.height)
}

fn replace_disallowed_profile(
    profile: &mut Option<Resolution>,
    default: Resolution,
    native: Option<Resolution>,
) {
    if profile.is_some_and(|resolution| !resolution_is_allowed(resolution, native)) {
        *profile = Some(default);
    }
}

fn initialize_profile(profile: &mut Option<Resolution>, default: Resolution) {
    if profile.is_none() {
        *profile = Some(default);
    }
}

fn cancel_pending_gaming_resolution(pending: &mut Option<PendingResolution>) -> bool {
    if pending.is_some_and(|pending| pending.profile == ResolutionProfile::Gaming) {
        *pending = None;
        true
    } else {
        false
    }
}

fn pending_resolution_for_mode(
    gaming_mode_active: bool,
    change_resolution: bool,
    target: Option<Resolution>,
) -> Option<PendingResolution> {
    if change_resolution {
        target.map(|target| PendingResolution::for_mode(gaming_mode_active, target))
    } else {
        None
    }
}

fn activation_choices(features: &FeatureChoices, change_resolution: bool) -> FeatureChoices {
    let mut choices = features.clone();
    choices.change_resolution &= change_resolution;
    choices
}

/// The area's absolute rectangle on the chosen monitor, when it is in use.
fn area_bounds(features: &FeatureChoices, monitor: &display::Monitor) -> Option<display::Bounds> {
    features
        .uses_area()
        .then(|| features.screen_area.bounds(monitor.bounds))
}

#[derive(Clone, Copy)]
enum CleanupAction {
    Freeze,
    Quit,
    Trim,
}

struct GuiApp {
    settings: Settings,
    native_window: Option<HWND>,
    window_transparency_reapply_pending: bool,
    display: DisplayPicker,
    audio: AudioPicker,
    errors: Vec<String>,
    pending_resolution: Option<(PendingResolution, String)>,
    tray_commands: Receiver<TrayCommand>,
    tray_icon: TrayIcon,
    tray_icon_state: TrayIconState,
    tray_menu: Menu,
    // One entry per saved game, kept so the menu is rebuilt only when they change.
    tray_profile_items: Vec<CheckMenuItem>,
    tray_profile_labels: Vec<String>,
    tray_mode_item: MenuItem,
    tray_mode_without_resolution_item: MenuItem,
    tray_taskbar_item: MenuItem,
    tray_menu_state: ModeVisualState,
    /// Whether the mode item currently names the restore hotkey.
    tray_hotkey_hint: Option<String>,
    /// The restore-hotkey text field, applied on Enter or when it loses focus.
    hotkey_draft: String,
    tray_tooltip: String,
    // Auto-hide was on and the Show taskbar button turned it off for now.
    taskbar_access: bool,
    /// The taskbar's auto-hide state and when it was read. Asking Explorer is a
    /// cross-process message that stalls while Explorer hangs, so the painted
    /// frame reuses a recent answer instead of asking every frame.
    taskbar_auto_hide_seen: Option<(Instant, bool)>,
    mode_transition: Option<ModeTransitionState>,
    activation_changes_resolution: bool,
    sound_player: sound::SoundPlayer,
    close_notice_open: bool,
    fixed_size_settle_passes: u8,
    restore_actions_failed: bool,
    quitting: bool,
    // The game Gaming Mode is following: its exit sends the pid down this channel.
    game_exit_sender: mpsc::Sender<u32>,
    game_exits: Receiver<u32>,
    watched_pid: Option<u32>,
    // A launcher shortcut (its path) that has run and whose game has not appeared yet.
    shortcut_wait: Option<String>,
    shortcut_sender: mpsc::Sender<game::ShortcutEvent>,
    shortcut_events: Receiver<game::ShortcutEvent>,
    active_game: Option<game::Session>,
    manual_game: Option<game::Session>,
    cleanup_prompt: Option<(CleanupAction, Vec<game::RunningApp>)>,
    next_boost_check: Instant,
    auto_freeze_applied: bool,
    game_watch: bgd_logic::boost::GameWatch<game::ProcessIdentity>,
    // Every game process already raised to Above normal.
    tuned_games: HashSet<game::ProcessIdentity>,
    last_ac_status: Option<bool>,
    game_undo: Option<game::Undo>,
    // Held only while Gaming Mode is on, so a game can be left without alt-tabbing.
    exit_hotkey: Option<hotkey::ExitHotkey>,
    exit_hotkey_tried: bool,
    exit_press_sender: mpsc::Sender<()>,
    exit_presses: Receiver<()>,
    running_apps: Vec<game::RunningApp>,
    resolution_tool: ResolutionTool,
    // Where the windows sat before Gaming Mode minimized them.
    window_layout: Option<layout::Layout>,
    // How many apps the Freeze button paused, and what the last app button did.
    frozen_apps: usize,
    apps_note: String,
    // The apps the "Quit other apps except" list offered the last time it was refreshed.
    quit_candidates: Vec<game::RunningApp>,
    // Quit waits for the apps to go on its own thread and reports back here.
    cleanup_sender: mpsc::Sender<CleanupOutcome>,
    cleanup_reports: Receiver<CleanupOutcome>,
    cleanup_running: bool,
    /// A watched game quit while a switch was already on screen.
    deferred_game_exit: Option<u32>,
    /// A mode switch asked for while a background cleanup ran (the hotkey, the
    /// tray or the button), with its change-resolution choice.
    toggle_after_cleanup: Option<bool>,
    /// A tray Quit asked for while a background cleanup ran. It wins
    /// over a queued switch, since quitting restores Desktop Mode anyway.
    quit_after_busy: bool,
    /// The previous process died mid-switch. Finish Desktop Mode on the first frame.
    restore_after_crash: bool,
}

impl GuiApp {
    fn new(
        creation_context: &eframe::CreationContext<'_>,
        start_minimized: bool,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        configure_context(&creation_context.egui_ctx);

        let stored = creation_context
            .storage
            .and_then(|storage| storage.get_string(STORAGE_KEY));
        let loaded = bgd_logic::settings::decode_settings(stored.as_deref());
        let mut settings = loaded.settings;
        let mut errors = Vec::new();
        if let (Some(error), Some(text)) = (loaded.corrupt, stored) {
            // The next save overwrites the store, so keep the unreadable copy.
            let kept = recovery_file(CORRUPT_SETTINGS_FILE)
                .filter(|path| fs::write(path, &text).is_ok())
                .map_or_else(String::new, |path| {
                    format!(" A copy is in {}.", path.display())
                });
            let message = format!(
                "Saved settings could not be read and were reset to the defaults ({error}).{kept}"
            );
            errors.push(message);
        }
        if settings.settings_version < CURRENT_SETTINGS_VERSION {
            migrate_settings(&mut settings, app::taskbar_auto_hide_enabled());
        }
        match load_durable_mode_state() {
            Ok(Some((mode_state, needs_persist))) => {
                mode_state.apply_to_settings(&mut settings);
                if needs_persist && let Err(error) = save_durable_mode_state(&mode_state) {
                    errors.push(format!(
                        "Persistent mode state could not be upgraded: {error}"
                    ));
                }
            }
            Ok(None) => {
                if let Err(error) =
                    save_durable_mode_state(&DurableModeState::from_settings(&settings))
                {
                    errors.push(format!("Persistent mode state is unavailable: {error}"));
                }
            }
            Err(error) => errors.push(format!("Persistent mode state is unavailable: {error}")),
        }
        settings.window_transparency = settings
            .window_transparency
            .min(behavior::MAX_TRANSPARENCY_PERCENT);
        if let Err(error) = bgd_logic::hotkey::parse_hotkey(&settings.restore_hotkey) {
            errors.push(format!(
                "Restore hotkey: {error} Using {} instead.",
                bgd_logic::hotkey::DEFAULT_RESTORE_HOTKEY
            ));
            bgd_logic::hotkey::DEFAULT_RESTORE_HOTKEY.clone_into(&mut settings.restore_hotkey);
        }

        match behavior::startup_at_login_enabled() {
            Ok(enabled) => settings.startup_at_login = enabled,
            Err(error) => errors.push(error),
        }

        let native_window = native_window_handle(creation_context);
        // eframe creates the root HWND hidden and invokes the app creator before
        // its first visible paint. Prime the restored alpha here to avoid an
        // opaque flash, then reapply it after eframe makes the window visible.
        match native_window {
            Some(hwnd) => {
                if let Err(error) =
                    behavior::set_window_transparency(hwnd, settings.window_transparency)
                {
                    errors.push(error);
                }
            }
            None => errors.push("Could not access the native window for transparency.".to_owned()),
        }

        let gaming_mode = settings.gaming_mode_active;
        let pending_resolution = settings.pending_resolution.map(|pending| {
            let target = pending.target;
            (
                pending,
                format!("The saved resolution change to {target} still needs to be retried."),
            )
        });

        let mut display = DisplayPicker::default();
        if let Err(error) = display.load(&mut settings) {
            errors.push(format!("Display modes are unavailable: {error}"));
        }
        let mut audio = AudioPicker::default();
        if let Err(error) = audio.load() {
            errors.push(error);
        }

        // A crash can leave the work area shrunk, apps frozen or the power plan
        // switched; the covers died with the process. Boost is not re-applied
        // after a restart.
        area::release();
        if let Err(error) = boost::resume_all() {
            errors.push(error);
        }
        if let Err(error) = perf::release() {
            errors.push(error);
        }
        let monitors = display::monitors();
        if gaming_mode
            && let Some(features) = &settings.active_mode_features
            && let Some(monitor) = resolve_monitor(&monitors, settings.gaming_monitor_id.as_deref())
            && let Some(bounds) = area_bounds(features, monitor)
            && let Err(error) = area::apply(GAMING_AREA_KEY, monitor.bounds, bounds)
        {
            errors.push(format!("Screen area: {error}"));
        }

        let mode_state = if gaming_mode {
            ModeVisualState::Gaming
        } else {
            ModeVisualState::Desktop
        };
        let tray_icon_state = if gaming_mode {
            TrayIconState::Gaming
        } else {
            TrayIconState::Desktop
        };
        let tray_profile_labels = tray_profile_labels(&settings.profiles);
        let (tray_icon, tray_menu_items, tray_commands) = create_tray(
            &creation_context.egui_ctx,
            tray_icon_state,
            mode_state,
            &tray_profile_labels,
        )?;

        if start_minimized {
            hide_to_tray(&creation_context.egui_ctx);
        }

        let (game_exit_sender, game_exits) = mpsc::channel();
        let (exit_press_sender, exit_presses) = mpsc::channel();
        let (cleanup_sender, cleanup_reports) = mpsc::channel();
        let (shortcut_sender, shortcut_events) = mpsc::channel();

        // Windows minimized by a run that crashed or was closed in Gaming Mode.
        // In Desktop Mode they are owed back now.
        let window_layout = layout::Layout::load_saved().and_then(|windows| {
            if gaming_mode {
                Some(windows)
            } else {
                windows.restore();
                None
            }
        });
        let saved_frame = game::load_saved_frame();
        let game_undo = if gaming_mode {
            saved_frame
        } else {
            if let Some(undo) = saved_frame {
                undo.apply();
            }
            None
        };
        let restore_after_crash =
            bgd_logic::should_finish_desktop_restore(switch_marker_present(), gaming_mode);
        if switch_marker_present() && !gaming_mode {
            clear_switch_marker();
            errors.push("A mode switch stopped before Windows was changed.".to_owned());
        }
        if restore_after_crash {
            let message =
                "The last mode switch was interrupted. Restoring Desktop Mode.".to_owned();
            errors.push(message);
        }
        // Everything shown at start-up also goes to app.log for bug reports.
        for error in errors
            .iter()
            .chain(pending_resolution.as_ref().map(|(_, error)| error))
        {
            crate::journal::error(error);
        }

        let mut app = Self {
            settings,
            native_window,
            // A tray-hidden startup is repaired when the tray opens it. Leaving
            // this pending while hidden would schedule needless repaint loops.
            window_transparency_reapply_pending: !start_minimized,
            display,
            audio,
            errors,
            pending_resolution,
            tray_commands,
            tray_icon,
            tray_icon_state,
            tray_menu: tray_menu_items.menu,
            tray_profile_items: tray_menu_items.profiles,
            tray_profile_labels,
            tray_mode_item: tray_menu_items.mode,
            tray_mode_without_resolution_item: tray_menu_items.mode_without_resolution,
            tray_taskbar_item: tray_menu_items.taskbar,
            tray_menu_state: mode_state,
            tray_hotkey_hint: None,
            hotkey_draft: String::new(),
            tray_tooltip: String::new(),
            taskbar_access: false,
            taskbar_auto_hide_seen: None,
            mode_transition: None,
            activation_changes_resolution: true,
            sound_player: sound::SoundPlayer::default(),
            close_notice_open: false,
            fixed_size_settle_passes: 0,
            restore_actions_failed: false,
            quitting: false,
            game_exit_sender,
            game_exits,
            watched_pid: None,
            shortcut_wait: None,
            shortcut_sender,
            shortcut_events,
            active_game: None,
            manual_game: None,
            cleanup_prompt: None,
            next_boost_check: Instant::now(),
            auto_freeze_applied: false,
            game_watch: bgd_logic::boost::GameWatch::default(),
            tuned_games: HashSet::new(),
            last_ac_status: None,
            game_undo,
            exit_hotkey: None,
            exit_hotkey_tried: false,
            exit_press_sender,
            exit_presses,
            running_apps: game::running_apps(),
            resolution_tool: ResolutionTool::default(),
            window_layout,
            frozen_apps: 0,
            apps_note: String::new(),
            quit_candidates: Vec::new(),
            cleanup_sender,
            cleanup_reports,
            cleanup_running: false,
            deferred_game_exit: None,
            toggle_after_cleanup: None,
            quit_after_busy: false,
            restore_after_crash,
        };
        app.refresh_resolution_tool();
        app.draft_native();
        Ok(app)
    }

    fn reapply_window_transparency_after_show(
        &mut self,
        context: &egui::Context,
        frame: &eframe::Frame,
    ) {
        if !self.window_transparency_reapply_pending {
            return;
        }

        self.native_window = native_window_handle(frame).or(self.native_window);
        let Some(hwnd) = self.native_window else {
            self.window_transparency_reapply_pending = false;
            push_unique_error(
                &mut self.errors,
                "Could not access the native window for transparency.".to_owned(),
            );
            return;
        };

        if !behavior::window_is_visible(hwnd) {
            context.request_repaint_after(Duration::from_millis(16));
            return;
        }

        self.window_transparency_reapply_pending = false;
        match behavior::set_window_transparency(hwnd, self.settings.window_transparency) {
            Ok(()) => remove_errors_containing(&mut self.errors, "transparency"),
            Err(error) => push_unique_error(&mut self.errors, error),
        }
    }

    fn toggle_mode(&mut self, context: &egui::Context, frame: &mut eframe::Frame) {
        // Switching modes turns auto-hide on or off.
        self.taskbar_auto_hide_seen = None;
        let _switch_mark = SwitchMark::arm();
        self.errors.clear();
        self.apps_note.clear();
        self.pending_resolution = None;
        // Monitors the Screen resolution card changed go back first: Gaming Mode
        // records the live resolution as the one to restore. When the card has
        // priority they stay as the card set them.
        let area_mode = self.settings.active_mode_features.as_ref().map_or_else(
            || self.activation_changes_resolution && self.settings.features.uses_area(),
            FeatureChoices::uses_area,
        );
        if self.settings.gaming_overrides_screen_resolution {
            let preserve = if area_mode {
                self.target_monitor().map(|monitor| monitor.id)
            } else {
                None
            };
            self.reset_resolution_tool_preserving_mode(preserve.as_deref());
        } else {
            self.end_resolution_trial(true);
        }
        let was_enabled = self.settings.gaming_mode_active;
        if was_enabled {
            // Before the taskbar's original state is restored below.
            self.end_taskbar_access();
            self.release_game();
            // Before the primary display and resolution go back: the area's
            // coordinates belong to the layout it was applied on.
            area::release();
            match boost::resume_all() {
                Ok(()) => self.frozen_apps = 0,
                Err(error) => push_unique_error(&mut self.errors, error),
            }
            if let Err(error) = perf::release() {
                push_unique_error(&mut self.errors, error);
            }
        }
        let choices = if was_enabled {
            self.settings
                .active_mode_features
                .clone()
                .unwrap_or_else(|| self.settings.features.clone())
        } else {
            let card_wins = self
                .target_monitor()
                .is_some_and(|monitor| self.card_area_for(&monitor).is_some());
            let choices = activation_choices(
                &self.settings.features,
                self.activation_changes_resolution && !card_wins,
            );
            self.activation_changes_resolution = true;
            if self.gaming_monitor_missing()
                && let Some(monitor) = self.target_monitor()
            {
                push_unique_error(
                    &mut self.errors,
                    format!(
                        "The saved Gaming Mode display is not connected, so Gaming Mode used {} instead.",
                        monitor.label
                    ),
                );
            }
            let previous_pending_resolution = self.settings.pending_resolution;
            let previous_output_snapshot = self.settings.output_before_activation.clone();
            let previous_primary = self.settings.primary_before_activation.clone();
            let driver_restore = if choices.changes_driver_resolution() {
                let Some(monitor) = self.target_monitor() else {
                    self.errors
                        .push("The Gaming Mode display is unavailable.".to_owned());
                    self.begin_fixed_size_settle(context);
                    return;
                };
                match display::current(Some(&monitor.device)) {
                    Ok(mode) => Some(DriverRestore {
                        monitor_id: monitor.id,
                        mode,
                    }),
                    Err(error) => {
                        self.errors
                            .push(format!("Could not read the current display mode: {error}"));
                        self.begin_fixed_size_settle(context);
                        return;
                    }
                }
            } else {
                None
            };
            if choices.change_output_device {
                let Some(_) = self.settings.gaming_output_device_id else {
                    self.errors
                        .push("Choose a Gaming Mode output device first.".to_owned());
                    self.begin_fixed_size_settle(context);
                    return;
                };
                match audio::default_output_snapshot() {
                    Ok(snapshot) => self.settings.output_before_activation = Some(snapshot),
                    Err(error) => {
                        push_unique_error(&mut self.errors, error);
                        self.begin_fixed_size_settle(context);
                        return;
                    }
                }
            } else {
                self.settings.output_before_activation = None;
            }
            // Remembered before Windows changes so a crash can still hand the
            // primary display back.
            self.settings.primary_before_activation = choices
                .make_monitor_primary
                .then(|| self.primary_to_replace())
                .flatten();
            let previous_driver_restore =
                std::mem::replace(&mut self.settings.driver_restore, driver_restore);
            self.settings.gaming_mode_active = true;
            self.settings.active_mode_features = Some(choices.clone());
            self.settings.taskbar_auto_hide_before_activation = choices
                .taskbar_auto_hide
                .then(app::taskbar_auto_hide_enabled);
            // Saved with the recovery record, so a crash still restores the
            // user's own icons and background rather than forcing them on.
            self.settings.desktop_before_activation =
                Some(app::desktop_look(choices.toggle_options()));
            self.settings.pending_resolution = pending_resolution_for_mode(
                true,
                choices.changes_driver_resolution(),
                self.settings.gaming_resolution,
            );

            // Commit a synchronous recovery record before changing Windows. A
            // crash at any later point can then be repaired or retried.
            if let Err(error) = self.persist_mode_state(frame) {
                self.settings.gaming_mode_active = false;
                self.settings.active_mode_features = None;
                self.settings.taskbar_auto_hide_before_activation = None;
                self.settings.desktop_before_activation = None;
                self.settings.pending_resolution = previous_pending_resolution;
                self.settings.driver_restore = previous_driver_restore;
                self.settings.output_before_activation = previous_output_snapshot;
                self.settings.primary_before_activation = previous_primary;
                push_unique_error(
                    &mut self.errors,
                    format!(
                        "Gaming Mode was not activated because its recovery state could not be saved: {error}"
                    ),
                );
                self.begin_fixed_size_settle(context);
                return;
            }
            choices
        };

        let report = if was_enabled {
            app::restore(
                choices.toggle_options(),
                self.settings.taskbar_auto_hide_before_activation,
                self.settings.desktop_before_activation.unwrap_or_default(),
            )
        } else {
            app::activate(choices.toggle_options())
        };

        let mut errors = report.errors;
        if !was_enabled && choices.minimize_all_windows {
            // Before the primary display switches, while the windows still sit
            // where they will be put back.
            let only = choices.scope(self.target_monitor().as_ref());
            let game_exe = self.selected_game_exe();
            let mut windows = layout::capture(only);
            windows.minimize(game_exe.as_deref().map(Path::new));
            windows.save();
            self.window_layout = Some(windows);
        }
        if choices.make_monitor_primary {
            let result = match (&self.settings.primary_before_activation, was_enabled) {
                // Restoring: hand the desktop back to the original primary.
                (Some(original), true) => display::set_primary(original),
                // Activating: `primary_before_activation` is only set when the
                // chosen monitor is not already primary.
                (Some(_), false) => self
                    .target_monitor()
                    .map_or(Ok(()), |monitor| display::set_primary(&monitor.id)),
                (None, _) => Ok(()),
            };
            if let Err(error) = result {
                errors.push(format!("Primary display: {error}"));
                if !was_enabled {
                    self.settings.primary_before_activation = None;
                }
            }
        }
        if !was_enabled
            && let Some(monitor) = self.target_monitor()
            && let Some(bounds) = area_bounds(&choices, &monitor)
            && let Err(error) = area::apply(GAMING_AREA_KEY, monitor.bounds, bounds)
        {
            errors.push(format!("Screen area: {error}"));
        }
        let audio_result = if choices.change_output_device {
            if was_enabled {
                self.settings
                    .output_before_activation
                    .as_ref()
                    .ok_or_else(|| {
                        "Audio output: The original output device is unavailable.".to_owned()
                    })
                    .and_then(audio::restore_output)
            } else {
                self.settings
                    .gaming_output_device_id
                    .as_deref()
                    .ok_or_else(|| "Audio output: No Gaming Mode device was selected.".to_owned())
                    .and_then(audio::select_output)
            }
        } else {
            Ok(())
        };
        if let Err(error) = audio_result {
            errors.push(error);
        }
        self.restore_actions_failed = was_enabled && !errors.is_empty();
        if self.restore_actions_failed {
            self.settings.active_mode_features = Some(choices.clone());
            errors.push(
                "Uncheck a failing action if Windows cannot restore it, then retry.".to_owned(),
            );
            if let Some(pending) = self.settings.pending_resolution {
                let target = pending.target;
                self.hold_pending_resolution(
                    pending,
                    format!("The saved resolution change to {target} still needs to be retried."),
                );
            }
        } else {
            if was_enabled {
                let original_taskbar_auto_hide = self.settings.taskbar_auto_hide_before_activation;
                let original_look = self.settings.desktop_before_activation.take();
                let previous_pending_resolution = self.settings.pending_resolution;
                let original_output_snapshot = self.settings.output_before_activation.clone();
                let original_primary = self.settings.primary_before_activation.take();
                self.settings.gaming_mode_active = false;
                self.settings.active_mode_features = None;
                self.settings.taskbar_auto_hide_before_activation = None;
                self.settings.pending_resolution = pending_resolution_for_mode(
                    false,
                    choices.changes_driver_resolution(),
                    self.settings
                        .driver_restore
                        .as_ref()
                        .map(|restore| restore.mode.resolution)
                        .or(self.settings.desktop_resolution),
                );
                self.settings.output_before_activation = None;

                // Windows actions are restored, but the app remains logically
                // active until the Desktop state is durably committed.
                if let Err(error) = self.persist_mode_state(frame) {
                    self.settings.gaming_mode_active = true;
                    self.settings.active_mode_features = Some(choices.clone());
                    self.settings.taskbar_auto_hide_before_activation = original_taskbar_auto_hide;
                    self.settings.desktop_before_activation = original_look;
                    self.settings.pending_resolution = previous_pending_resolution;
                    self.settings.output_before_activation = original_output_snapshot;
                    self.settings.primary_before_activation = original_primary;
                    self.restore_actions_failed = true;
                    errors.push(format!(
                        "Windows was restored, but Desktop Mode could not be saved. Retry the restore: {error}"
                    ));
                }
            }

            if self.settings.gaming_mode_active != was_enabled {
                self.apply_pending_resolution();
                // Last, once the resolution and primary display are back and
                // the windows' old coordinates mean the same thing again.
                if was_enabled && let Some(windows) = self.window_layout.take() {
                    windows.restore();
                }
            }
        }

        if self.settings.sounds_enabled
            && let Some(cue) = sound::transition_cue(was_enabled, self.settings.gaming_mode_active)
        {
            self.sound_player.play(cue);
        }

        // Keeps a failed trial revert reported above.
        for error in errors {
            push_unique_error(&mut self.errors, error);
        }
        self.refresh_resolution_tool();
        if let Err(error) = self.persist_mode_state(frame) {
            push_unique_error(
                &mut self.errors,
                format!("Could not update the persistent mode state: {error}"),
            );
        }
        // ChangeDisplaySettingsW can synchronously alter the viewport placement.
        // Reassert the immutable dimensions now and again after Windows settles.
        self.begin_fixed_size_settle(context);
    }

    fn persist_mode_state(&self, frame: &mut eframe::Frame) -> Result<(), String> {
        save_durable_mode_state(&DurableModeState::from_settings(&self.settings))?;
        if let Some(storage) = frame.storage_mut() {
            store_settings(storage, &self.settings);
            storage.flush();
        }
        Ok(())
    }

    fn apply_pending_resolution(&mut self) {
        let Some(pending) = self.settings.pending_resolution else {
            return;
        };
        match self.apply_profile_resolution(pending) {
            Ok(()) => self.settings.pending_resolution = None,
            Err(error) => self.hold_pending_resolution(pending, error),
        }
    }

    /// Shows a resolution change that still needs a retry, and logs its reason
    /// once: a retry failing the same way again is not logged again.
    fn hold_pending_resolution(&mut self, pending: PendingResolution, error: String) {
        let current = self
            .pending_resolution
            .as_ref()
            .map(|(_, shown)| shown.as_str());
        if bgd_logic::is_new_message(current, &error) {
            crate::journal::error(&error);
        }
        self.pending_resolution = Some((pending, error));
    }

    fn begin_fixed_size_settle(&mut self, context: &egui::Context) {
        self.fixed_size_settle_passes = FIXED_SIZE_SETTLE_PASSES;
        request_fixed_window_size(context);
        context.request_repaint();
    }

    fn visual_state(&self, gaming_mode: bool) -> ModeVisualState {
        match (gaming_mode, self.mode_transition) {
            (false, Some(ModeTransitionState::EnterPressed(_))) => ModeVisualState::EnterPressed,
            (false, Some(ModeTransitionState::ApplyingGaming(_))) => ModeVisualState::Activating,
            (true, Some(ModeTransitionState::RestorePressed(_))) => ModeVisualState::RestorePressed,
            (true, Some(ModeTransitionState::ApplyingDesktop(_))) => ModeVisualState::Restoring,
            (false, _) => ModeVisualState::Desktop,
            (true, _) => ModeVisualState::Gaming,
        }
    }

    /// The tray's Quit: restores Desktop Mode first, and stays open if that fails
    /// so the error can be read and retried.
    fn quit_from_tray(&mut self, context: &egui::Context, frame: &mut eframe::Frame) {
        if self.settings.gaming_mode_active {
            self.toggle_mode(context, frame);
            if self.settings.gaming_mode_active || self.pending_resolution.is_some() {
                return;
            }
        }
        self.quitting = true;
        context.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn request_mode_toggle(&mut self, context: &egui::Context, now: f64) {
        self.request_mode_toggle_with_resolution(context, now, true);
    }

    fn request_mode_toggle_with_resolution(
        &mut self,
        context: &egui::Context,
        now: f64,
        change_resolution: bool,
    ) {
        match bgd_logic::toggle_request(self.mode_transition.is_some(), self.cleanup_running) {
            bgd_logic::ToggleRequest::Start => {}
            bgd_logic::ToggleRequest::Ignore => return,
            bgd_logic::ToggleRequest::Queue => {
                // Before the background freeze, this press would have waited in
                // the queue; dropping it left the hotkey looking dead.
                self.toggle_after_cleanup = Some(change_resolution);
                const WAITING: &str = " The mode switch follows when this finishes.";
                if !self.apps_note.ends_with(WAITING) {
                    self.apps_note.push_str(WAITING);
                }
                return;
            }
        }
        if !self.settings.gaming_mode_active
            && self
                .settings
                .pending_resolution
                .is_some_and(|pending| pending.profile == ResolutionProfile::Desktop)
        {
            push_unique_error(
                &mut self.errors,
                "Finish restoring the previous display mode before starting another game."
                    .to_owned(),
            );
            return;
        }

        self.errors.clear();
        self.pending_resolution = None;
        let gaming_mode = self.settings.gaming_mode_active;
        self.activation_changes_resolution = gaming_mode || change_resolution;
        self.mode_transition = Some(if gaming_mode {
            ModeTransitionState::RestorePressed(now)
        } else {
            ModeTransitionState::EnterPressed(now)
        });
        if self.settings.sounds_enabled {
            self.sound_player.warm_up();
        }
        context.request_repaint();
    }

    fn clear_mode_transition(&mut self) {
        self.mode_transition = None;
    }

    fn request_close_to_tray(&mut self, context: &egui::Context) {
        if self.settings.tray_close_notice_acknowledged {
            hide_to_tray(context);
        } else {
            self.close_notice_open = true;
            context.request_repaint();
        }
    }

    fn desired_tray_icon_state(&self, state: ModeVisualState, now: f64) -> TrayIconState {
        match state {
            ModeVisualState::Desktop | ModeVisualState::EnterPressed => TrayIconState::Desktop,
            ModeVisualState::Gaming | ModeVisualState::RestorePressed => TrayIconState::Gaming,
            ModeVisualState::Activating | ModeVisualState::Restoring => activating_tray_icon_state(
                self.mode_transition
                    .map_or(0.0, |transition| now - transition.started_at()),
            ),
        }
    }

    fn sync_tray_icon(&mut self, state: TrayIconState) {
        if state == self.tray_icon_state {
            return;
        }

        let result = tray_status_icon(state)
            .and_then(|icon| self.tray_icon.set_icon(Some(icon)).map_err(Into::into));
        match result {
            Ok(()) => self.tray_icon_state = state,
            Err(error) => {
                let message = format!("Could not update the system-tray status icon: {error}");
                push_unique_error(&mut self.errors, message);
            }
        }
    }

    fn sync_tray_menu(&mut self, state: ModeVisualState) {
        let desktop = matches!(state, ModeVisualState::Desktop);
        let labels = tray_profile_labels(&self.settings.profiles);
        let rebuilt = labels != self.tray_profile_labels;
        if rebuilt {
            for item in self.tray_profile_items.drain(..) {
                let _ = self.tray_menu.remove(&item);
            }
            self.tray_profile_items = tray_profile_items(&labels, desktop);
            for (offset, item) in self.tray_profile_items.iter().enumerate() {
                let _ = self
                    .tray_menu
                    .insert(item, TRAY_PROFILE_MENU_POSITION + offset);
            }
            self.tray_profile_labels = labels;
        }
        // Windows flips a check item on every click, so the marks are reasserted
        // from the selection each frame rather than trusted.
        if !self.tray_profile_labels.is_empty() {
            for (index, item) in self.tray_profile_items.iter().enumerate() {
                let checked = tray_profile_checked(index, self.settings.selected_profile);
                if item.is_checked() != checked {
                    item.set_checked(checked);
                }
            }
        }
        let hotkey = self
            .exit_hotkey
            .is_some()
            .then(|| self.restore_hotkey().to_string());
        let tooltip = tray_tooltip(state, hotkey.as_deref());
        if tooltip != self.tray_tooltip && self.tray_icon.set_tooltip(Some(&tooltip)).is_ok() {
            self.tray_tooltip = tooltip;
        }
        if !rebuilt && state == self.tray_menu_state && hotkey == self.tray_hotkey_hint {
            return;
        }

        // Saved games can only be started from Desktop Mode; the placeholder never is.
        if !self.tray_profile_labels.is_empty() {
            for item in &self.tray_profile_items {
                item.set_enabled(desktop);
            }
        }
        let (label, enabled) = tray_mode_menu_presentation(state);
        let label = match &hotkey {
            Some(keys) if matches!(state, ModeVisualState::Gaming) => format!("{label}  ({keys})"),
            _ => label,
        };
        self.tray_mode_item.set_text(label);
        self.tray_hotkey_hint = hotkey;
        self.tray_mode_item.set_enabled(enabled);
        self.tray_mode_without_resolution_item.set_enabled(desktop);
        self.tray_taskbar_item
            .set_enabled(matches!(state, ModeVisualState::Gaming));
        self.tray_menu_state = state;
    }

    /// Gaming Mode may auto-hide the taskbar; this brings it back for now (it
    /// docks at the bottom of the screen area) and hides it again on a second press.
    /// Auto-hide as Explorer reported it within the last two seconds.
    fn taskbar_auto_hides(&mut self) -> bool {
        const FRESH: Duration = Duration::from_secs(2);
        let now = Instant::now();
        match self.taskbar_auto_hide_seen {
            Some((at, hides)) if now.duration_since(at) < FRESH => hides,
            _ => {
                let hides = app::taskbar_auto_hide_enabled();
                self.taskbar_auto_hide_seen = Some((now, hides));
                hides
            }
        }
    }

    fn toggle_taskbar_access(&mut self) {
        self.taskbar_auto_hide_seen = None;
        if self.taskbar_access {
            self.end_taskbar_access();
        } else if app::taskbar_auto_hide_enabled() {
            app::set_taskbar_auto_hide_enabled(false);
            self.taskbar_access = true;
            self.tray_taskbar_item.set_text(taskbar_access_label(true));
        }
    }

    /// Puts auto-hide back after a temporary Show taskbar. Idempotent.
    fn end_taskbar_access(&mut self) {
        self.taskbar_auto_hide_seen = None;
        if std::mem::take(&mut self.taskbar_access) {
            app::set_taskbar_auto_hide_enabled(true);
            self.tray_taskbar_item.set_text(taskbar_access_label(false));
        }
    }

    fn target_monitor(&self) -> Option<display::Monitor> {
        resolve_monitor(
            &display::monitors(),
            self.settings.gaming_monitor_id.as_deref(),
        )
        .cloned()
    }

    /// The saved restore hotkey; a value that no longer parses means the default.
    fn restore_hotkey(&self) -> hotkey::Hotkey {
        bgd_logic::hotkey::restore_hotkey_or_default(&self.settings.restore_hotkey)
    }

    /// Validates and saves the typed hotkey. In Desktop Mode it is tried once so
    /// a combination another app owns is reported now, not mid-game; in Gaming
    /// Mode the live registration is replaced.
    fn apply_hotkey_draft(&mut self) {
        let keys = match bgd_logic::hotkey::parse_hotkey(&self.hotkey_draft) {
            Ok(keys) => keys,
            Err(error) => {
                push_unique_error(&mut self.errors, format!("Restore hotkey: {error}"));
                self.hotkey_draft = self.restore_hotkey().to_string();
                return;
            }
        };
        remove_errors_containing(&mut self.errors, "Restore hotkey:");
        let label = keys.to_string();
        self.hotkey_draft.clone_from(&label);
        if label == self.restore_hotkey().to_string() && self.settings.restore_hotkey == label {
            return;
        }
        let previous = self.restore_hotkey().to_string();
        remove_errors_containing(&mut self.errors, &hotkey_in_use_message(&previous));
        self.settings.restore_hotkey = label.clone();
        if bgd_logic::hotkey::hotkey_wanted(
            self.settings.gaming_mode_active,
            self.settings.hotkey_enters_gaming,
        ) {
            // Held now: swap the live registration; a conflict is reported by the sync.
            self.exit_hotkey = None;
            self.exit_hotkey_tried = false;
        } else if hotkey::ExitHotkey::register(keys, || {}).is_none() {
            push_unique_error(&mut self.errors, hotkey_in_use_message(&label));
        }
    }

    /// A Gaming Mode display was chosen but is not attached now. An empty list
    /// means enumeration failed, which is not the same as unplugged.
    fn gaming_monitor_missing(&self) -> bool {
        let monitors = display::monitors();
        !monitors.is_empty()
            && bgd_logic::saved_monitor_missing(
                self.settings.gaming_monitor_id.as_deref(),
                monitors.iter().map(|monitor| monitor.id.as_str()),
            )
    }

    /// The current primary monitor's id, when the chosen monitor is another one.
    fn primary_to_replace(&self) -> Option<String> {
        self.target_monitor().filter(|monitor| !monitor.primary)?;
        display::monitors()
            .into_iter()
            .find(|monitor| monitor.primary)
            .map(|monitor| monitor.id)
    }

    /// The selected profile's game exe; for a launcher shortcut, the game it led to
    /// last time (none until it has run once).
    fn selected_game_exe(&self) -> Option<String> {
        let exe = self
            .settings
            .selected_profile
            .and_then(|index| self.settings.profiles.get(index))
            .map(|profile| profile.exe.trim().to_owned())
            .filter(|exe| !exe.is_empty())?;
        if game::is_shortcut(Path::new(&exe)) {
            self.settings
                .shortcut_games
                .get(&shortcut_key(&exe))
                .cloned()
        } else {
            Some(exe)
        }
    }

    fn cleanup_game(&self) -> game::Session {
        if let Some(game) = &self.manual_game
            && game.resolve().window_owner.is_some()
        {
            return game.clone();
        }
        if let Some(game) = &self.active_game {
            return game.clone();
        }
        game::Session::new(self.selected_game_exe().map(PathBuf::from), None, None)
    }

    fn selected_profile_mut(&mut self) -> Option<&mut GameProfile> {
        let index = self.settings.selected_profile?;
        self.settings.profiles.get_mut(index)
    }

    /// Adds a profile that starts from the current Gaming Mode choices and selects it.
    fn new_profile(&mut self) {
        let settings = &mut self.settings;
        settings.profiles.push(GameProfile {
            exe: String::new(),
            monitor_id: settings.gaming_monitor_id.clone(),
            features: settings.features.clone(),
            gaming_resolution: settings.gaming_resolution,
            gaming_output_device_id: settings.gaming_output_device_id.clone(),
        });
        settings.selected_profile = Some(settings.profiles.len() - 1);
    }

    /// Loads a profile's saved choices into the controls (`None` keeps them as they are).
    fn select_profile(&mut self, index: Option<usize>, frame: &mut eframe::Frame) {
        self.settings.selected_profile = index;
        if let Some(profile) = self.selected_profile_mut().map(|profile| profile.clone()) {
            self.settings.features = profile.features;
            self.settings.gaming_resolution = profile.gaming_resolution;
            self.settings.gaming_output_device_id = profile.gaming_output_device_id;
            self.settings.gaming_monitor_id = profile.monitor_id;
        }
        self.reload_display(frame);
    }

    /// The controls are the working copy; mirror them into the selected profile.
    fn sync_selected_profile(&mut self) {
        let settings = &mut self.settings;
        let Some(profile) = settings
            .selected_profile
            .and_then(|index| settings.profiles.get_mut(index))
        else {
            return;
        };
        profile.features = settings.features.clone();
        profile.gaming_resolution = settings.gaming_resolution;
        profile.gaming_output_device_id = settings.gaming_output_device_id.clone();
        profile.monitor_id = settings.gaming_monitor_id.clone();
    }

    /// Re-reads the chosen monitor's modes after the monitor or profile changed.
    fn reload_display(&mut self, frame: &mut eframe::Frame) {
        self.errors.clear();
        if cancel_pending_gaming_resolution(&mut self.settings.pending_resolution) {
            self.pending_resolution = None;
        }
        if let Err(error) = self.display.load(&mut self.settings) {
            self.errors
                .push(format!("Display modes are unavailable: {error}"));
        }
        self.refresh_resolution_tool();
        if let Err(error) = self.persist_mode_state(frame) {
            self.errors
                .push(format!("Could not save the Gaming settings: {error}"));
        }
    }

    /// A dropped .exe or launcher shortcut fills an empty selected profile,
    /// otherwise it becomes a new one.
    fn use_dropped_game(&mut self, path: &Path) {
        if self.settings.gaming_mode_active {
            return;
        }
        if !game::is_shortcut(path)
            && !path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        {
            self.errors
                .push("Drop a game .exe or a shortcut (.lnk) to save it in a profile.".to_owned());
            return;
        }
        if self
            .selected_profile_mut()
            .is_none_or(|profile| !profile.exe.is_empty())
        {
            self.new_profile();
        }
        if let Some(profile) = self.selected_profile_mut() {
            profile.exe = path.display().to_string();
        }
    }

    /// Starts (or adopts, if already open) the selected game and follows it, so
    /// quitting the game ends Gaming Mode. No profile or exe is fine: Gaming Mode
    /// then only changes the desktop.
    fn launch_selected_game(&mut self, context: &egui::Context) {
        let Some(exe) = self
            .selected_profile_mut()
            .map(|profile| profile.exe.trim().to_owned())
            .filter(|exe| !exe.is_empty())
        else {
            return;
        };
        if game::is_shortcut(Path::new(&exe)) {
            self.launch_shortcut(context, exe);
        } else {
            self.follow_game(context, PathBuf::from(exe));
        }
    }

    /// Runs a launcher shortcut and waits (off the UI thread) for the game it opens.
    /// The game is followed from `follow_game` once it shows up.
    fn launch_shortcut(&mut self, context: &egui::Context, lnk: String) {
        let remembered = self
            .settings
            .shortcut_games
            .get(&shortcut_key(&lnk))
            .map(PathBuf::from);
        let sender = self.shortcut_sender.clone();
        let context = context.clone();
        game::launch_shortcut(PathBuf::from(&lnk), remembered, move |event| {
            let _ = sender.send(event);
            context.request_repaint();
        });
        self.shortcut_wait = Some(lnk);
    }

    /// What the shortcut's worker found: follow the game, or report why not.
    fn shortcut_finished(&mut self, context: &egui::Context, event: game::ShortcutEvent) {
        let Some(lnk) = self.shortcut_wait.take() else {
            return;
        };
        if !self.settings.gaming_mode_active {
            return;
        }
        match event {
            game::ShortcutEvent::Game(exe) => {
                self.settings
                    .shortcut_games
                    .insert(shortcut_key(&lnk), exe.display().to_string());
                self.follow_game(context, exe);
            }
            game::ShortcutEvent::Failed(error) => push_unique_error(&mut self.errors, error),
        }
    }

    /// Starts (or adopts, if already open) `exe`, places it and follows it.
    fn follow_game(&mut self, context: &egui::Context, exe: PathBuf) {
        // Fresh bounds: the resolution change may have moved or resized the monitor.
        let features = self
            .settings
            .active_mode_features
            .clone()
            .unwrap_or_else(|| self.settings.features.clone());
        let target = self.target_monitor().map(|monitor| {
            let area = self
                .card_area_for(&monitor)
                .filter(area::ScreenArea::is_active)
                .map(|card| card.bounds(monitor.bounds))
                .or_else(|| area_bounds(&features, &monitor));
            game::WindowTarget {
                bounds: area.unwrap_or(monitor.bounds),
                keep_in_area: area.is_some(),
            }
        });
        let started = match game::start(&exe, target) {
            Ok(started) => started,
            Err(error) => {
                push_unique_error(&mut self.errors, error);
                return;
            }
        };
        let pid = started.pid;
        if let Some(warning) = started.warning {
            push_unique_error(&mut self.errors, warning);
        }
        self.active_game = Some(game::Session::new(
            Some(exe),
            started.root,
            started.job.clone(),
        ));
        self.manual_game = None;
        self.next_boost_check = Instant::now();
        self.auto_freeze_applied = false;
        self.game_watch = bgd_logic::boost::GameWatch::default();
        self.tuned_games.clear();
        self.last_ac_status = None;
        let sender = self.game_exit_sender.clone();
        let context = context.clone();
        let grace = if started.adopted {
            Duration::ZERO
        } else {
            game::LAUNCHER_HANDOFF_GRACE
        };
        match game::watch(pid, started.job, grace, move || {
            let _ = sender.send(pid);
            context.request_repaint();
        }) {
            Ok(()) => self.watched_pid = Some(pid),
            Err(error) => push_unique_error(&mut self.errors, error),
        }
        // Keep the undo even when the process cannot be watched, so Desktop Mode
        // can still put the frame back. Dropping it here leaves the window borderless.
        self.game_undo = started.undo;
        if let (Some(undo), Some(root)) = (&self.game_undo, started.root) {
            undo.persist(root);
        }
    }

    /// Holds the exit hotkey exactly while Gaming Mode is on; a combination another
    /// app owns is tried once per Gaming Mode session, not every frame.
    fn sync_exit_hotkey(&mut self, context: &egui::Context) {
        if !bgd_logic::hotkey::hotkey_wanted(
            self.settings.gaming_mode_active,
            self.settings.hotkey_enters_gaming,
        ) {
            self.exit_hotkey = None;
            self.exit_hotkey_tried = false;
        } else if !self.exit_hotkey_tried {
            self.exit_hotkey_tried = true;
            let sender = self.exit_press_sender.clone();
            let context = context.clone();
            let keys = self.restore_hotkey();
            self.exit_hotkey = hotkey::ExitHotkey::register(keys, move || {
                let _ = sender.send(());
                context.request_repaint();
            });
            if self.exit_hotkey.is_none() {
                push_unique_error(&mut self.errors, hotkey_in_use_message(&keys.to_string()));
            }
        }
    }

    fn sync_session_boost(&mut self, context: &egui::Context, animation_time: f64) {
        let Some(game) = self.active_game.clone() else {
            return;
        };
        let Some(features) = self.settings.active_mode_features.as_ref() else {
            return;
        };
        let auto_freeze = features.auto_freeze;
        let priority = features.boost_performance;
        let power = features.performance_power_on_ac;
        if self.mode_transition.is_some() || self.cleanup_running {
            return;
        }
        const INTERVAL: Duration = Duration::from_secs(2);
        let now = Instant::now();
        if now < self.next_boost_check {
            context.request_repaint_after(self.next_boost_check - now);
            return;
        }
        self.next_boost_check = now + INTERVAL;
        context.request_repaint_after(INTERVAL);
        let resolved = game.resolve();
        let owner = resolved.window_owner;
        // Only read when the window is gone: a minimized game still owns the
        // boost until its process exits.
        let observed_alive = owner.is_none()
            && self
                .game_watch
                .observed
                .is_some_and(|game| game::ProcessIdentity::read(game.pid) == Some(game));
        let tick = self.game_watch.tick(owner, observed_alive);
        if tick.gone {
            self.request_mode_toggle(context, animation_time);
            return;
        }
        let running = tick.running;
        if priority {
            // The exe that was started and the exe that actually runs are often not
            // the same (a launcher hands off to the real game), so raise every
            // process of the game, including ones it starts later.
            for &identity in resolved.family.difference(&self.tuned_games) {
                if let Err(error) = perf::prioritize(identity) {
                    push_unique_error(&mut self.errors, error);
                }
            }
            if bgd_logic::boost::release_priority_due(
                resolved.family.is_empty(),
                self.tuned_games.is_empty(),
            ) && let Err(error) = perf::release_priority()
            {
                push_unique_error(&mut self.errors, error);
            }
            self.tuned_games = resolved.family;
        }
        if power {
            let on_ac = running.is_some() && perf::on_ac_power();
            if let Some(on_ac) =
                bgd_logic::boost::power_change(self.last_ac_status, running.is_some(), on_ac)
            {
                let result = if on_ac {
                    perf::power_high()
                } else {
                    perf::release_power()
                };
                if let Err(error) = result {
                    push_unique_error(&mut self.errors, error);
                }
                self.last_ac_status = Some(on_ac);
            }
        }
        if bgd_logic::boost::auto_freeze_due(auto_freeze, self.auto_freeze_applied, tick.stable) {
            self.auto_freeze_applied = true;
            if self.frozen_apps == 0 {
                match self.cleanup_scope() {
                    Ok(only) => {
                        let keep = self.settings.quit_keep.clone();
                        self.spawn_cleanup(
                            context,
                            "Auto-freeze is pausing other apps...",
                            move || CleanupOutcome::Freeze {
                                result: boost::suspend_others(&game, only, &keep, true),
                                auto: true,
                            },
                        );
                    }
                    Err(error) => self.apps_note = error,
                }
            }
        }
    }

    /// What the Screen resolution card set on `monitor` (inactive for a plain driver
    /// resolution), when it overrides Gaming Mode there.
    fn card_area_for(&self, monitor: &display::Monitor) -> Option<area::ScreenArea> {
        if self.settings.gaming_overrides_screen_resolution {
            return None;
        }
        let tool = &self.resolution_tool;
        tool.touched(&monitor.id)
            .map(|entry| entry.area)
            .or_else(|| {
                tool.saved
                    .contains(&monitor.id)
                    .then(area::ScreenArea::default)
            })
    }

    /// Ends the follow-up on the current game and gives an adopted window its frame back.
    fn release_game(&mut self) {
        self.watched_pid = None;
        // stop_guarding below also ends a shortcut worker that is still waiting.
        self.shortcut_wait = None;
        self.active_game = None;
        self.manual_game = None;
        self.cleanup_prompt = None;
        game::stop_guarding();
        if let Some(undo) = self.game_undo.take().or_else(game::load_saved_frame) {
            undo.apply();
        }
    }

    fn apply_profile_resolution(&self, pending: PendingResolution) -> Result<(), String> {
        let exact = self.settings.driver_restore.as_ref();
        let monitor = match exact {
            Some(restore) => display::monitors()
                .into_iter()
                .find(|monitor| monitor.id == restore.monitor_id)
                .ok_or("Reconnect the Gaming Mode display to finish the resolution change.")?,
            // Without an exact record the desktop size would otherwise go to
            // whichever monitor stands in for an unplugged Gaming display.
            None if pending.profile == ResolutionProfile::Desktop
                && self.gaming_monitor_missing() =>
            {
                return Err(
                    "Reconnect the Gaming Mode display to finish the resolution change.".to_owned(),
                );
            }
            None => self
                .target_monitor()
                .ok_or("The Gaming Mode display is unavailable.")?,
        };
        let device = Some(monitor.device.as_str());
        let current = display::current(device)
            .map_err(|error| format!("Could not read the current display mode: {error}"))?;
        let target = pending.target;
        let refresh = match pending.profile {
            ResolutionProfile::Desktop => exact
                .map(|restore| restore.mode.refresh)
                .filter(|&refresh| refresh > 1),
            ResolutionProfile::Gaming if current.resolution != target => {
                display::gaming_refresh(device, target, current.refresh).map_err(|error| {
                    format!("Could not select a refresh rate for {target}: {error}")
                })?
            }
            ResolutionProfile::Gaming => None,
        };
        if !mode_differs(current, target, refresh) {
            return Ok(());
        }
        change_mode(device, target, refresh)
    }

    /// The monitor the Screen resolution card is editing.
    fn tool_monitor(&self) -> Option<display::Monitor> {
        resolve_monitor(
            &self.display.monitors,
            self.resolution_tool.monitor_id.as_deref(),
        )
        .cloned()
    }

    /// Re-reads the edited monitor's live mode and what it offers; the draft area stays.
    fn refresh_resolution_tool(&mut self) {
        // A change moves the monitors' bounds, which the area preview uses.
        self.display.monitors = display::monitors();
        let monitor = self.tool_monitor();
        let device = monitor.as_ref().map(|monitor| monitor.device.as_str());
        let tool = &mut self.resolution_tool;
        tool.monitor_id = monitor.as_ref().map(|monitor| monitor.id.clone());
        tool.current = display::current(device).ok();
        let offered = tool
            .current
            .and_then(|current| offered_resolutions(device, current.resolution).ok());
        (tool.resolutions, tool.native) = offered.unwrap_or_default();
        match tool.current {
            Some(current) => tool.select(device, current.resolution),
            None => (tool.resolution, tool.refresh, tool.refresh_rates) = (None, None, Vec::new()),
        }
    }

    /// Starts the draft at the edited monitor's maximum, its native mode. Nothing
    /// changes until Apply, so the app never touches a display by itself.
    fn draft_native(&mut self) {
        let monitor = self.tool_monitor();
        let device = monitor.as_ref().map(|monitor| monitor.device.as_str());
        if let Some(native) = self.resolution_tool.native
            && !self.resolution_tool.area.is_active()
        {
            self.resolution_tool.select(device, native);
        }
    }

    /// Makes one display primary in Desktop Mode. Windows keeps the primary at
    /// (0, 0), so every display's bounds shift; the covers are re-placed on them.
    /// Gaming Mode's own `primary_before_activation` is deliberately left alone.
    fn make_primary(&mut self, id: &str) {
        self.errors.clear();
        if let Err(error) = display::set_primary(id) {
            push_unique_error(&mut self.errors, format!("Primary display: {error}"));
        }
        // Re-read even after a failure: the driver may have moved something.
        self.refresh_resolution_tool();
        self.sync_tool_areas();
    }

    /// Save keeps the driver changes for good: a pending one counts as kept, and
    /// the displays stop being reset on quit or by Reset.
    fn save_resolution_tool(&mut self) {
        self.end_resolution_trial(true);
        self.resolution_tool.save();
    }

    /// Applies the card's draft to the edited monitor only, then waits for Keep.
    fn apply_resolution_tool(&mut self, context: &egui::Context) {
        let Some(monitor) = self.tool_monitor() else {
            return;
        };
        self.errors.clear();
        let device = Some(monitor.device.as_str());
        // Read live, so a change made elsewhere in Windows is what Revert returns to.
        let live = match display::current(device) {
            Ok(live) => live,
            Err(error) => {
                self.errors
                    .push(format!("Could not read the current resolution: {error}"));
                return;
            }
        };
        let tool = &mut self.resolution_tool;
        let before = tool.touched(&monitor.id).cloned();
        tool.saved.retain(|id| *id != monitor.id);
        let area = tool.area;
        // Recorded first, so a failure below still has the state to roll back to.
        tool.upsert(Touched {
            id: monitor.id.clone(),
            device: monitor.device.clone(),
            original: before.as_ref().map_or(live, |entry| entry.original),
            area,
        });
        tool.trial = Some(ResolutionTrial {
            id: monitor.id.clone(),
            device: monitor.device.clone(),
            mode: live,
            before,
            expires: Instant::now() + RESOLUTION_TRIAL,
        });
        // An area leaves the driver mode alone; the two are alternatives.
        let change = match tool.resolution {
            Some(resolution)
                if !area.is_active() && mode_differs(live, resolution, tool.refresh) =>
            {
                change_mode(device, resolution, tool.refresh)
            }
            _ => Ok(()),
        };
        match change {
            Ok(()) => {
                self.sync_tool_areas();
                self.refresh_resolution_tool();
            }
            Err(error) => {
                self.end_resolution_trial(false);
                push_unique_error(&mut self.errors, error);
            }
        }
        // A resolution change can move or resize the window like a mode switch does.
        self.begin_fixed_size_settle(context);
    }

    /// Keep leaves the change in place; anything else puts the monitor back as it was.
    fn end_resolution_trial(&mut self, keep: bool) {
        let Some(trial) = self.resolution_tool.trial.take() else {
            return;
        };
        if keep {
            return;
        }
        area::release_key(&tool_area_key(&trial.id));
        match trial.before {
            Some(entry) => self.resolution_tool.upsert(entry),
            None => self
                .resolution_tool
                .touched
                .retain(|entry| entry.id != trial.id),
        }
        let device = Some(trial.device.as_str());
        let (resolution, refresh) = (trial.mode.resolution, Some(trial.mode.refresh));
        let restored = match display::current(device) {
            Ok(live) if !mode_differs(live, resolution, refresh) => Ok(()),
            _ => change_mode(device, resolution, refresh),
        };
        if let Err(error) = restored {
            push_unique_error(&mut self.errors, error);
        }
        self.sync_tool_areas();
        self.refresh_resolution_tool();
    }

    /// Puts every changed monitor back to native and takes all covers off. A
    /// monitor that is no longer connected has nothing left to reset.
    fn reset_resolution_tool(&mut self) {
        self.reset_resolution_tool_preserving_mode(None);
    }

    fn reset_resolution_tool_preserving_mode(&mut self, preserve: Option<&str>) {
        self.end_resolution_trial(false);
        let monitors = display::monitors();
        let mut failed = Vec::new();
        for mut entry in std::mem::take(&mut self.resolution_tool.touched) {
            if preserve == Some(entry.id.as_str()) {
                area::release_key(&tool_area_key(&entry.id));
                entry.area = area::ScreenArea::default();
                failed.push(entry);
                continue;
            }
            let Some(monitor) = monitors.iter().find(|monitor| monitor.id == entry.id) else {
                area::release_key(&tool_area_key(&entry.id));
                continue;
            };
            // A monitor plugged back in may carry a new device name.
            let entry = Touched {
                device: monitor.device.clone(),
                area: area::ScreenArea::default(),
                ..entry
            };
            if let Err(error) = reset_monitor(&entry) {
                push_unique_error(&mut self.errors, error);
                failed.push(entry);
            }
        }
        self.resolution_tool.touched = failed;
        self.resolution_tool.area = area::ScreenArea::default();
        self.sync_tool_areas();
        self.refresh_resolution_tool();
    }

    /// Lays every changed monitor's covers again, since a resolution change can
    /// shift the others, and keeps the app window above them so Keep, Revert and
    /// Reset stay clickable.
    fn sync_tool_areas(&mut self) {
        for entry in self.resolution_tool.touched.clone() {
            if let Err(error) = set_tool_area(&entry.id, entry.area) {
                push_unique_error(&mut self.errors, error);
            }
        }
        if let Some(window) = self.native_window {
            let level = if self.resolution_tool.holds_covers() {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            // SAFETY: restacks this process's own window; it neither moves, resizes nor activates it.
            let _ = unsafe {
                SetWindowPos(
                    window,
                    Some(level),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            };
        }
    }

    fn show_mode_button(&mut self, ui: &mut egui::Ui, state: ModeVisualState) {
        let (mut label, spinner) = mode_button_presentation(state);
        if matches!(state, ModeVisualState::Gaming) && self.exit_hotkey.is_some() {
            label = format!("{label}  ({})", self.restore_hotkey());
        }

        let enabled = mode_button_enabled(state);
        let width = ui.available_width();
        let response = ui
            .add_enabled_ui(enabled, |ui| {
                animated_text_button(
                    ui,
                    &label,
                    Vec2::new(width, 48.0),
                    AnimatedButtonTone::Primary,
                    spinner,
                )
            })
            .inner
            .on_hover_text(mode_status_description(state));

        if response.clicked() {
            self.request_mode_toggle(ui.ctx(), ui.input(|input| input.time));
        }
    }

    fn show_profile(&mut self, ui: &mut egui::Ui, gaming_mode: bool, frame: &mut eframe::Frame) {
        const BUTTON: Vec2 = Vec2::new(64.0, 34.0);
        let previous_monitor = self.settings.gaming_monitor_id.clone();
        let monitors = self.display.monitors.clone();
        let monitor_text = match &previous_monitor {
            Some(id) => monitors
                .iter()
                .find(|monitor| &monitor.id == id)
                .map_or("Saved display (not connected)", |monitor| {
                    monitor.label.as_str()
                }),
            None => monitors
                .first()
                .map_or("No display found", |monitor| monitor.label.as_str()),
        }
        .to_owned();
        let labels: Vec<String> = self
            .settings
            .profiles
            .iter()
            .enumerate()
            .map(|(index, profile)| profile_label(profile, index))
            .collect();
        let mut selected = self.settings.selected_profile;
        let (mut add, mut remove) = (false, false);
        let mut forget_shortcut = None;

        card(ui, |ui| {
            ui.add_enabled_ui(!gaming_mode, |ui| {
                style_resolution_combo(ui);
                ui.visuals_mut().extreme_bg_color = Color32::from_rgb(14, 18, 28);

                ui.horizontal(|ui| {
                    let combo_width =
                        ui.available_width() - 2.0 * (BUTTON.x + ui.spacing().item_spacing.x);
                    let selected_text = selected
                        .and_then(|index| labels.get(index))
                        .map_or("No game profile", String::as_str);
                    egui::ComboBox::from_id_salt("game-profile-combo")
                        .width(combo_width)
                        .selected_text(
                            RichText::new(selected_text)
                                .size(13.5)
                                .color(Color32::WHITE),
                        )
                        .popup_style(resolution_combo_popup_style())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut selected, None, "No game profile");
                            for (index, label) in labels.iter().enumerate() {
                                ui.selectable_value(&mut selected, Some(index), label);
                            }
                        });
                    add = animated_text_button(
                        ui,
                        "New",
                        BUTTON,
                        AnimatedButtonTone::Secondary,
                        false,
                    )
                    .clicked();
                    ui.add_enabled_ui(selected.is_some(), |ui| {
                        remove = animated_text_button(
                            ui,
                            "Delete",
                            BUTTON,
                            AnimatedButtonTone::Secondary,
                            false,
                        )
                        .clicked();
                    });
                });

                if let Some(profile) = selected.and_then(|i| self.settings.profiles.get_mut(i)) {
                    ui.add_space(6.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut profile.exe)
                            .hint_text("Game .exe or shortcut .lnk (or drop the file here)")
                            .desired_width(f32::INFINITY)
                            .margin(Margin::symmetric(12, 8))
                            .font(FontId::proportional(13.5)),
                    );

                    ui.add_space(6.0);
                    let apps = self.running_apps.clone();
                    let mut picked = None;
                    let opened = egui::ComboBox::from_id_salt("running-app-combo")
                        .width(ui.available_width())
                        .selected_text(
                            RichText::new("Pick from open apps")
                                .size(13.5)
                                .color(TEXT_MUTED),
                        )
                        .popup_style(resolution_combo_popup_style())
                        .show_ui(ui, |ui| {
                            if apps.is_empty() {
                                ui.label(RichText::new("No open apps found").color(TEXT_MUTED));
                            }
                            for app in &apps {
                                ui.selectable_value(
                                    &mut picked,
                                    Some(app.exe.clone()),
                                    running_app_label(app),
                                );
                            }
                        });
                    // The list is rebuilt on each click so it shows what is open now.
                    if opened.response.clicked() {
                        self.running_apps = game::running_apps();
                    }
                    if let Some(exe) = picked {
                        profile.exe = exe.display().to_string();
                    }

                    if game::is_shortcut(Path::new(profile.exe.trim())) {
                        let key = shortcut_key(&profile.exe);
                        let remembered = self.settings.shortcut_games.get(&key);
                        let note = match (remembered, &self.shortcut_wait) {
                            (_, Some(_)) => {
                                "Waiting for the game to open from the shortcut…".to_owned()
                            }
                            (Some(exe), None) => format!(
                                "Shortcut opens {}",
                                Path::new(exe).file_name().map_or_else(
                                    || exe.clone(),
                                    |name| name.to_string_lossy().into_owned()
                                )
                            ),
                            (None, None) => {
                                "Shortcut: the game it opens is remembered after the first run."
                                    .to_owned()
                            }
                        };
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(note).size(12.5).color(TEXT_MUTED));
                            if remembered.is_some()
                                && animated_text_button(
                                    ui,
                                    "Forget",
                                    Vec2::new(64.0, 26.0),
                                    AnimatedButtonTone::Secondary,
                                    false,
                                )
                                .on_hover_text("Forget the remembered game if it was the wrong one")
                                .clicked()
                            {
                                forget_shortcut = Some(key.clone());
                            }
                        });
                    }
                }

                ui.add_space(6.0);
                egui::ComboBox::from_id_salt("gaming-monitor-combo")
                    .width(ui.available_width())
                    .selected_text(RichText::new(monitor_text).size(13.5).color(Color32::WHITE))
                    .popup_style(resolution_combo_popup_style())
                    .show_ui(ui, |ui| {
                        for monitor in &monitors {
                            ui.selectable_value(
                                &mut self.settings.gaming_monitor_id,
                                Some(monitor.id.clone()),
                                &monitor.label,
                            );
                        }
                    });
            });
        });

        if let Some(key) = forget_shortcut {
            self.settings.shortcut_games.remove(&key);
        }

        // Monitor changes first: they reload the modes a profile switch would also reload.
        if self.settings.gaming_monitor_id != previous_monitor {
            self.settings.gaming_resolution = None;
            self.reload_display(frame);
        } else if add {
            self.new_profile();
        } else if remove {
            if let Some(index) = selected.filter(|&index| index < self.settings.profiles.len()) {
                self.settings.profiles.remove(index);
            }
            self.settings.selected_profile = None;
        } else if selected != self.settings.selected_profile {
            self.select_profile(selected, frame);
        }
    }

    fn show_gaming_options(
        &mut self,
        ui: &mut egui::Ui,
        gaming_mode: bool,
        frame: &mut eframe::Frame,
    ) {
        let previous_gaming_resolution = self.settings.gaming_resolution;
        let previous_output_device = self.settings.gaming_output_device_id.clone();
        let resolutions = self.display.resolutions.clone();
        let available_resolutions = self.display.available_resolutions.clone();
        let native_resolution = self.display.native;
        let area_monitor = resolve_monitor(
            &self.display.monitors,
            self.settings.gaming_monitor_id.as_deref(),
        )
        .map(|monitor| monitor.bounds);

        card(ui, |ui| {
            ui.add_enabled_ui(!gaming_mode || self.restore_actions_failed, |ui| {
                accent_checkbox(
                    ui,
                    &mut self.settings.features.taskbar_auto_hide,
                    "Auto-hide the taskbar",
                );
                accent_checkbox(
                    ui,
                    &mut self.settings.features.desktop_icons,
                    "Hide desktop icons",
                );
                accent_checkbox(
                    ui,
                    &mut self.settings.features.desktop_background,
                    "Use a solid black desktop background",
                );
                accent_checkbox(
                    ui,
                    &mut self.settings.features.minimize_all_windows,
                    "Minimize open windows",
                )
                .on_hover_text(
                    "Windows that were showing return to the same place and size, and ones that were already minimized stay minimized, when Desktop Mode returns.",
                );
                accent_checkbox(
                    ui,
                    &mut self.settings.features.make_monitor_primary,
                    "Make the chosen monitor primary",
                );
                accent_checkbox(
                    ui,
                    &mut self.settings.features.single_display,
                    "Only affect the chosen monitor",
                )
                .on_hover_text(
                    "Minimizing, freezing and quitting apps leave the windows and apps on your other monitors alone. An app with a window on another monitor is not frozen or closed. The desktop background, icons and taskbar always apply to every monitor.",
                );
                accent_checkbox(
                    ui,
                    &mut self.settings.features.boost_performance,
                    "Boost game CPU priority",
                )
                .on_hover_text(
                    "Temporarily raises the game to Above normal priority: the exe you started, the exe that actually runs when a launcher hands off to it, and the helpers they start.",
                );
                accent_checkbox(ui, &mut self.settings.features.auto_freeze, "Auto-freeze other apps")
                    .on_hover_text("Freeze eligible apps after the game window appears. Resume them when the game exits.");
                accent_checkbox(ui, &mut self.settings.features.performance_power_on_ac, "High Performance on AC")
                    .on_hover_text("Use the High Performance power plan while this game is running on external power.");
            });

            if gaming_mode && self.restore_actions_failed {
                ui.add_space(3.0);
                ui.label(
                    RichText::new("Adjust the failing action, then retry desktop restore.")
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
            }

            ui.add_space(4.0);
            ui.add_enabled_ui(!gaming_mode || self.restore_actions_failed, |ui| {
                accent_checkbox(
                    ui,
                    &mut self.settings.features.change_resolution,
                    "Change resolution:",
                );
            });
            ui.add_space(3.0);
            gaming_resolution_combo_box(
                ui,
                "gaming-resolution-combo",
                &resolutions,
                &available_resolutions,
                native_resolution,
                &mut self.settings.gaming_resolution,
            );
            if self.settings.features.change_resolution
                && let Some(monitor) = area_monitor
            {
                ui.add_enabled_ui(!gaming_mode || self.restore_actions_failed, |ui| {
                    screen_area_controls(
                        ui,
                        &mut self.settings.features.screen_area,
                        monitor,
                        self.settings.gaming_resolution,
                    );
                });
            }

            ui.add_space(7.0);
            ui.add_enabled_ui(!gaming_mode || self.restore_actions_failed, |ui| {
                accent_checkbox(
                    ui,
                    &mut self.settings.features.change_output_device,
                    "Change audio output:",
                );
            });
            ui.add_space(3.0);
            gaming_output_combo_box(
                ui,
                &self.audio.devices,
                &mut self.settings.gaming_output_device_id,
            );

            if gaming_mode && self.restore_actions_failed {
                self.settings.active_mode_features = Some(self.settings.features.clone());
            }
        });

        if self.settings.gaming_resolution != previous_gaming_resolution {
            let area = &mut self.settings.features.screen_area;
            if let Some(resolution) = self.settings.gaming_resolution
                && area.is_active()
            {
                (area.width, area.height) = (resolution.width, resolution.height);
            }
            self.errors.clear();
            if cancel_pending_gaming_resolution(&mut self.settings.pending_resolution) {
                self.pending_resolution = None;
            }
            if let Err(error) = self.persist_mode_state(frame) {
                push_unique_error(
                    &mut self.errors,
                    format!("Could not save the updated Gaming resolution: {error}"),
                );
            }
        }
        if self.settings.gaming_output_device_id != previous_output_device {
            self.errors.clear();
            if let Err(error) = self.persist_mode_state(frame) {
                push_unique_error(
                    &mut self.errors,
                    format!("Could not save the updated Gaming audio output: {error}"),
                );
            }
        }
    }

    fn show_other_apps(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.label(RichText::new("Other apps").size(15.0).strong());
            ui.label(
                RichText::new("Acts right away, in either mode.")
                    .size(12.5)
                    .color(TEXT_MUTED),
            );
            ui.add_space(2.0);
            self.show_other_app_buttons(ui);
        });
    }

    fn show_other_app_buttons(&mut self, ui: &mut egui::Ui) {
        const GAP: f32 = 8.0;
        let size = Vec2::new((ui.available_width() - GAP) / 2.0, 36.0);
        let frozen = self.frozen_apps > 0;
        let mut action = None;
        let mut resume = false;
        ui.add_enabled_ui(self.mode_transition.is_none() && !self.cleanup_running, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                let label = if frozen { "Resume frozen apps" } else { "Freeze other apps" };
                if animated_text_button(ui, label, size, AnimatedButtonTone::Secondary, false)
                    .on_hover_text("Pause eligible apps while keeping their work in memory. The Keep open list applies to Freeze and Quit.")
                    .clicked()
                {
                    if frozen { resume = true; } else { action = Some(CleanupAction::Freeze); }
                }
                if animated_text_button(ui, "Quit other apps", size, AnimatedButtonTone::Secondary, false)
                    .on_hover_text("Ask eligible apps to close, then force-close any still running after 5 seconds, including tray apps. Unsaved work in forced apps is lost. Virtual desktops are preserved.")
                    .clicked()
                {
                    action = Some(CleanupAction::Quit);
                }
            });
            if animated_text_button(ui, "Free up memory", Vec2::new(ui.available_width(), 36.0), AnimatedButtonTone::Secondary, false)
                .on_hover_text("Trim eligible apps’ working sets. They may need to reload that memory when used again.")
                .clicked()
            {
                action = Some(CleanupAction::Trim);
            }
        });

        if self.show_keep_list(ui) {
            match self.cleanup_scope() {
                Ok(only) => self.quit_candidates = boost::closable_apps(&self.cleanup_game(), only),
                Err(error) => self.apps_note = error,
            }
        }
        if resume {
            match boost::resume_all() {
                Ok(()) => {
                    self.frozen_apps = 0;
                    self.apps_note = "Resumed the frozen apps.".to_owned();
                }
                Err(error) => self.apps_note = error,
            }
        }
        if let Some(action) = action {
            let game = self.cleanup_game();
            if game.resolve().window_owner.is_some() {
                self.run_cleanup(action, game, true, ui.ctx());
            } else {
                self.cleanup_prompt = Some((action, boost::game_suggestions()));
            }
        }
        self.show_cleanup_prompt(ui.ctx());
        if !self.apps_note.is_empty() {
            ui.add_space(3.0);
            ui.label(RichText::new(&self.apps_note).size(12.0).color(TEXT_MUTED));
        }
    }

    fn cleanup_scope(&self) -> Result<Option<display::Bounds>, String> {
        let features = self
            .settings
            .active_mode_features
            .as_ref()
            .unwrap_or(&self.settings.features);
        if !features.single_display {
            return Ok(None);
        }
        let monitor = match self.settings.gaming_monitor_id.as_deref() {
            Some(id) => display::monitors()
                .into_iter()
                .find(|monitor| monitor.id == id),
            None => self.target_monitor(),
        };
        monitor
            .map(|monitor| Some(monitor.bounds))
            .ok_or_else(|| "The selected monitor is unavailable. Cleanup was skipped.".to_owned())
    }

    fn show_cleanup_prompt(&mut self, context: &egui::Context) {
        let Some((action, apps)) = self.cleanup_prompt.as_ref() else {
            return;
        };
        let action = *action;
        let mut selected = None;
        let mut no_game = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::new("identify-game")).show(context, |ui| {
            ui.heading("Which game should stay open?");
            ui.label("The active game could not be verified. Choose it below, or confirm that no game is running.");
            egui::ScrollArea::vertical().max_height(230.0).show(ui, |ui| {
                for app in apps {
                    if ui.button(running_app_label(app)).clicked() {
                        selected = Some(app.exe.clone());
                    }
                }
            });
            ui.horizontal(|ui| {
                no_game = ui.button("No game is running").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if let Some(exe) = selected {
            let game = self.cleanup_game().with_manual_app(exe);
            self.cleanup_prompt = None;
            if game.resolve().window_owner.is_none() {
                self.apps_note =
                    "That app no longer has a visible window. Choose the game again.".to_owned();
                return;
            }
            self.manual_game = Some(game.clone());
            self.run_cleanup(action, game, true, context);
        } else if no_game {
            self.cleanup_prompt = None;
            let game = self.cleanup_game();
            self.run_cleanup(action, game, false, context);
        } else if cancel || modal.should_close() {
            self.cleanup_prompt = None;
        }
    }

    fn run_cleanup(
        &mut self,
        action: CleanupAction,
        game: game::Session,
        require_game: bool,
        context: &egui::Context,
    ) {
        if self.mode_transition.is_some() || self.cleanup_running {
            return;
        }
        let only = match self.cleanup_scope() {
            Ok(only) => only,
            Err(error) => {
                self.apps_note = error;
                return;
            }
        };
        let keep = self.settings.quit_keep.clone();
        match action {
            CleanupAction::Trim => {
                self.spawn_cleanup(context, "Freeing memory...", move || {
                    CleanupOutcome::Trim(boost::free_memory(&game, &keep, require_game))
                });
            }
            CleanupAction::Freeze => {
                self.spawn_cleanup(context, "Freezing other apps...", move || {
                    CleanupOutcome::Freeze {
                        result: boost::suspend_others(&game, only, &keep, require_game),
                        auto: false,
                    }
                });
            }
            CleanupAction::Quit => {
                if let Err(error) = boost::resume_all() {
                    self.apps_note = error;
                    return;
                }
                self.frozen_apps = 0;
                self.spawn_cleanup(
                    context,
                    "Asking other apps to close, then forcing the rest...",
                    move || {
                        CleanupOutcome::Quit(boost::close_others(&game, only, &keep, require_game))
                    },
                );
            }
        }
    }

    /// Runs a cleanup off the UI thread: walking and trimming or pausing every
    /// process can take long enough on a busy machine to freeze the window.
    /// While it runs, mode switches and other cleanups wait (`cleanup_running`),
    /// so Desktop Mode cannot resume apps that are still being frozen.
    fn spawn_cleanup(
        &mut self,
        context: &egui::Context,
        note: &str,
        work: impl FnOnce() -> CleanupOutcome + Send + 'static,
    ) {
        self.cleanup_running = true;
        self.apps_note = note.to_owned();
        let (sender, context) = (self.cleanup_sender.clone(), context.clone());
        thread::spawn(move || {
            let _ = sender.send(work());
            context.request_repaint();
        });
    }

    fn finish_cleanup(&mut self, outcome: CleanupOutcome) {
        self.cleanup_running = false;
        self.apps_note = match outcome {
            CleanupOutcome::Quit(report) => {
                report.map_or_else(|error| error, |report| quit_note(&report))
            }
            CleanupOutcome::Trim(report) => {
                report.map_or_else(|error| error, |report| memory_note(&report))
            }
            CleanupOutcome::Freeze {
                result: Ok(count),
                auto,
            } => {
                self.frozen_apps = count;
                if auto {
                    format!("Auto-freeze paused {}.", app_count(count))
                } else {
                    format!("Froze {}.", app_count(count))
                }
            }
            CleanupOutcome::Freeze {
                result: Err(error), ..
            } => error,
        };
    }

    fn show_keep_list(&mut self, ui: &mut egui::Ui) -> bool {
        let count = self.settings.quit_keep.len();
        let title = if count == 0 {
            "Keep open".to_owned()
        } else {
            format!("Keep open ({count})")
        };
        let mut refresh = false;
        let response = egui::CollapsingHeader::new(RichText::new(title).size(13.0))
            .id_salt("quit-keep-open")
            .show(ui, |ui| {
                ui.label("Selected apps stay open for both Freeze and Quit. The active game and essential Windows processes are always protected.");
                let mut apps = self.quit_candidates.clone();
                for saved in &self.settings.quit_keep {
                    let exe = PathBuf::from(saved);
                    if apps.iter().any(|app| game::same_path(&app.exe, &exe)) { continue; }
                    let title = exe.file_stem().map_or_else(|| saved.clone(), |name| name.to_string_lossy().into_owned());
                    apps.push(game::RunningApp { title, exe });
                }
                if apps.is_empty() { ui.label("No other apps found."); }
                for app in apps {
                    let keep_list = &mut self.settings.quit_keep;
                    let mut keep = boost::is_kept(&app.exe, keep_list);
                    if accent_checkbox(ui, &mut keep, &running_app_label(&app)).on_hover_text(app.exe.display().to_string()).changed() {
                        keep_list.retain(|kept| !game::same_path(Path::new(kept), &app.exe));
                        if keep { keep_list.push(app.exe.to_string_lossy().into_owned()); }
                    }
                }
                refresh = ui.small_button("Refresh").clicked();
            });
        refresh || response.header_response.clicked()
    }

    /// A Desktop Mode way to change one display at a time, by a driver resolution
    /// and refresh rate or a positioned screen area. Several displays can be
    /// changed in turn and one button puts them all back to native.
    fn show_resolution_tool(&mut self, ui: &mut egui::Ui, gaming_mode: bool) {
        const GAP: f32 = 8.0;
        const PRIMARY_BUTTON: Vec2 = Vec2::new(112.0, 34.0);
        let monitors = self.display.monitors.clone();
        let monitor = self.tool_monitor();
        let device = monitor.as_ref().map(|monitor| monitor.device.clone());
        let editable = !gaming_mode && self.mode_transition.is_none();
        let previous_id = monitor.as_ref().map(|monitor| monitor.id.clone());
        let previous = self.resolution_tool.resolution;
        let applied = self.resolution_tool.applied_area();
        let mut picked = previous_id.clone();
        let mut quit_reset = self.settings.reset_resolution_on_quit;
        let mut gaming_overrides = self.settings.gaming_overrides_screen_resolution;
        let (mut apply, mut reset, mut save, mut keep) = (false, false, false, None);
        let mut switch_primary = false;

        card(ui, |ui| {
            egui::CollapsingHeader::new(RichText::new("Screen resolution").size(15.0).strong())
                .default_open(true)
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    let tool = &mut self.resolution_tool;
                    let native = tool.native;
                    let changed = tool.touched.len();
                    let trial_remaining = tool.trial.as_ref().map(|trial| {
                        trial
                            .expires
                            .saturating_duration_since(Instant::now())
                            .as_secs_f32()
                    });

                    let status = match (gaming_mode, tool.current) {
                        (true, _) => "Gaming Mode owns the displays. Restore Desktop Mode to change them here.".to_owned(),
                        (false, Some(current)) => format!(
                            "Now {current} on this display{}. Every other display stays as it is.",
                            if previous_id.as_ref().is_some_and(|id| tool.saved.contains(id)) {
                                ", saved"
                            } else {
                                ""
                            }
                        ),
                        (false, None) => "This display's resolution is unavailable.".to_owned(),
                    };
                    ui.label(RichText::new(status).size(12.5).color(TEXT_MUTED));
                    ui.add_space(6.0);

                    // Switching displays keeps a pending change, so one can be
                    // changed, then the next, then both reset together.
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        let combo_width = ui.available_width() - PRIMARY_BUTTON.x - GAP;
                        ui.add_enabled_ui(editable, |ui| {
                            ui.scope(|ui| {
                                style_resolution_combo(ui);
                                let text = monitor
                                    .as_ref()
                                    .map_or("No display found", |monitor| monitor.label.as_str());
                                egui::ComboBox::from_id_salt("screen-display-combo")
                                    .width(combo_width)
                                    .selected_text(
                                        RichText::new(text).size(13.5).color(Color32::WHITE),
                                    )
                                    .popup_style(resolution_combo_popup_style())
                                    .show_ui(ui, |ui| {
                                        for monitor in &monitors {
                                            let label = if tool.touched(&monitor.id).is_some() {
                                                format!("{}  (changed)", monitor.label)
                                            } else if tool.saved.contains(&monitor.id) {
                                                format!("{}  (saved)", monitor.label)
                                            } else {
                                                monitor.label.clone()
                                            };
                                            ui.selectable_value(
                                                &mut picked,
                                                Some(monitor.id.clone()),
                                                label,
                                            );
                                        }
                                    });
                            });
                        });
                        let is_primary = monitor.as_ref().is_none_or(|monitor| monitor.primary);
                        let blocker =
                            primary_switch_blocker(editable, is_primary, tool.trial.is_some());
                        ui.add_enabled_ui(blocker.is_none(), |ui| {
                            let tone = if is_primary {
                                AnimatedButtonTone::Secondary
                            } else {
                                AnimatedButtonTone::Primary
                            };
                            let label = if is_primary { "Primary" } else { "Make primary" };
                            let response = animated_text_button(ui, label, PRIMARY_BUTTON, tone, false)
                                .on_hover_text("Makes this the primary display: Windows puts the taskbar and desktop there, and overlays such as NVIDIA's appear on it.");
                            switch_primary = response.clicked();
                            if let Some(reason) = blocker {
                                response.on_disabled_hover_text(reason);
                            }
                        });
                    });

                    if let Some(bounds) = monitor.as_ref().map(|monitor| monitor.bounds) {
                        ui.add_space(6.0);
                        ui.add_enabled_ui(editable && trial_remaining.is_none(), |ui| {
                            // A first area starts at the picked smaller resolution, else
                            // most of the height, the usual "taskbar-sized strip hidden" case.
                            let preferred = tool
                                .resolution
                                .filter(|resolution| {
                                    resolution.width < bounds.width
                                        || resolution.height < bounds.height
                                })
                                .map_or((bounds.width, bounds.height * 9 / 10), |resolution| {
                                    (resolution.width, resolution.height)
                                });
                            placement_row(ui, &mut tool.area, bounds, preferred);
                            ui.add_space(4.0);
                            if tool.area.is_active() {
                                area_editor(ui, &mut tool.area, bounds);
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(
                                        "The display keeps its mode; the rest of it is covered in black.",
                                    )
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                let resolutions = tool.resolutions.clone();
                                gaming_resolution_combo_box(
                                    ui,
                                    "screen-resolution-combo",
                                    &resolutions,
                                    &resolutions,
                                    native,
                                    &mut tool.resolution,
                                );
                                if !tool.refresh_rates.is_empty() {
                                    ui.add_space(6.0);
                                    ui.scope(|ui| {
                                        style_resolution_combo(ui);
                                        let rates = tool.refresh_rates.clone();
                                        egui::ComboBox::from_id_salt("screen-refresh-combo")
                                            .width(ui.available_width())
                                            .selected_text(
                                                RichText::new(tool.refresh.map_or_else(
                                                    || "Default refresh rate".to_owned(),
                                                    |rate| format!("{rate} Hz"),
                                                ))
                                                .size(13.5)
                                                .color(Color32::WHITE),
                                            )
                                            .popup_style(resolution_combo_popup_style())
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(
                                                    &mut tool.refresh,
                                                    None,
                                                    "Default refresh rate",
                                                );
                                                for rate in rates {
                                                    ui.selectable_value(
                                                        &mut tool.refresh,
                                                        Some(rate),
                                                        format!("{rate} Hz"),
                                                    );
                                                }
                                            });
                                    });
                                }
                            }
                        });
                    }

                    ui.add_space(8.0);
                    let button = Vec2::new((ui.available_width() - GAP) / 2.0, 36.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        if trial_remaining.is_some() {
                            let revert = animated_text_button(
                                ui,
                                "Revert",
                                button,
                                AnimatedButtonTone::Secondary,
                                false,
                            );
                            let kept = animated_text_button(
                                ui,
                                "Keep",
                                button,
                                AnimatedButtonTone::Primary,
                                false,
                            );
                            if kept.clicked() {
                                keep = Some(true);
                            } else if revert.clicked() {
                                keep = Some(false);
                            }
                        } else {
                            let can_native = editable
                                && native.is_some()
                                && (tool.area.is_active() || native != tool.resolution);
                            ui.add_enabled_ui(can_native, |ui| {
                                if animated_text_button(
                                    ui,
                                    "Native",
                                    button,
                                    AnimatedButtonTone::Secondary,
                                    false,
                                )
                                .on_hover_text("Draft this display's native resolution.")
                                .clicked()
                                {
                                    tool.area = area::ScreenArea::default();
                                    tool.resolution = native;
                                }
                            });
                            ui.add_enabled_ui(
                                editable && tool.has_pending_change(applied),
                                |ui| {
                                    apply = animated_text_button(
                                        ui,
                                        "Apply",
                                        button,
                                        AnimatedButtonTone::Primary,
                                        false,
                                    )
                                    .clicked();
                                },
                            );
                        }
                    });
                    if let Some(remaining) = trial_remaining {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!(
                                "Keep this change? Reverting in {} s.",
                                remaining.ceil()
                            ))
                            .size(12.5)
                            .color(TEXT_MUTED),
                        );
                    }

                    ui.add_space(8.0);
                    let label = match changed {
                        0 => "Reset to native".to_owned(),
                        count => format!("Reset {count} to native"),
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        ui.add_enabled_ui(editable && tool.has_saveable(), |ui| {
                            save = animated_text_button(
                                ui,
                                "Save",
                                button,
                                AnimatedButtonTone::Secondary,
                                false,
                            )
                            .on_hover_text("Keeps the resolution changes made here after the app closes. Black screen areas cannot be saved; they end when the app quits.")
                            .clicked();
                        });
                        ui.add_enabled_ui(editable && changed > 0, |ui| {
                            reset = animated_text_button(
                                ui,
                                &label,
                                button,
                                AnimatedButtonTone::Secondary,
                                false,
                            )
                            .on_hover_text("Puts every display changed here (and not saved) back to its native resolution and takes its black covers off.")
                            .clicked();
                        });
                    });
                    ui.add_space(4.0);
                    accent_checkbox(ui, &mut quit_reset, "Reset unsaved displays to native on quit");
                    accent_checkbox(ui, &mut gaming_overrides, "Gaming Mode overrides these settings")
                        .on_hover_text("On: starting Gaming Mode puts the displays changed here back to native, then applies the Gaming resolution. Off: a display changed or saved here keeps its resolution and screen area, and Gaming Mode leaves its resolution alone.");
                });
        });

        self.settings.reset_resolution_on_quit = quit_reset;
        self.settings.gaming_overrides_screen_resolution = gaming_overrides;
        if picked != previous_id {
            self.end_resolution_trial(true);
            self.resolution_tool.monitor_id = picked;
            self.refresh_resolution_tool();
            self.resolution_tool.load_area();
            self.draft_native();
        } else if let Some(resolution) = self.resolution_tool.resolution
            && self.resolution_tool.resolution != previous
        {
            self.resolution_tool.select(device.as_deref(), resolution);
        }
        if switch_primary && let Some(id) = &previous_id {
            self.make_primary(id);
        }
        if apply {
            self.apply_resolution_tool(ui.ctx());
        }
        if save {
            self.save_resolution_tool();
        }
        if reset {
            self.errors.clear();
            self.reset_resolution_tool();
            self.begin_fixed_size_settle(ui.ctx());
        }
        if let Some(keep) = keep {
            self.end_resolution_trial(keep);
        }
    }

    fn show_application_behavior(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            egui::CollapsingHeader::new(RichText::new("Application behavior").size(15.0).strong())
                .default_open(false)
                .show(ui, |ui| self.show_application_behavior_options(ui));
        });
    }

    fn show_application_behavior_options(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);

        let previous_startup = self.settings.startup_at_login;
        let startup_response =
            accent_checkbox(ui, &mut self.settings.startup_at_login, "Start at login");
        if startup_response.changed() {
            let result = behavior::set_startup_at_login(
                self.settings.startup_at_login,
                self.settings.startup_minimized,
            );
            if let Err(error) = result {
                self.settings.startup_at_login = previous_startup;
                push_unique_error(&mut self.errors, error);
            } else {
                remove_errors_containing(&mut self.errors, "Windows login setting");
            }
        }

        let previous_minimized = self.settings.startup_minimized;
        let minimized_response = accent_checkbox(
            ui,
            &mut self.settings.startup_minimized,
            "Start minimized into the system tray",
        );
        if minimized_response.changed() && self.settings.startup_at_login {
            if let Err(error) =
                behavior::set_startup_at_login(true, self.settings.startup_minimized)
            {
                self.settings.startup_minimized = previous_minimized;
                push_unique_error(&mut self.errors, error);
            } else {
                remove_errors_containing(&mut self.errors, "Windows login setting");
            }
        }

        accent_checkbox(ui, &mut self.settings.sounds_enabled, "Enable sounds");

        if self.hotkey_draft.is_empty() {
            self.hotkey_draft = self.restore_hotkey().to_string();
        }
        let hotkey_response = ui
            .horizontal(|ui| {
                ui.label(RichText::new("Restore hotkey").color(TEXT_MUTED));
                ui.add(
                    egui::TextEdit::singleline(&mut self.hotkey_draft)
                        .desired_width(150.0)
                        .hint_text(bgd_logic::hotkey::DEFAULT_RESTORE_HOTKEY),
                )
                .on_hover_text(
                    "Leaves Gaming Mode from a full-screen game. Ctrl, Alt or Win plus a letter, digit or F1–F24.",
                )
            })
            .inner;
        if hotkey_response.lost_focus() {
            self.apply_hotkey_draft();
        }
        // No re-registration here: the next frame's sync takes the hotkey when it
        // becomes wanted and releases it when it no longer is. Dropping a held one
        // only to take it straight back risked a false "in use" message.
        accent_checkbox(
            ui,
            &mut self.settings.hotkey_enters_gaming,
            "The hotkey also starts Gaming Mode with the selected game",
        );

        let previous_transparency = self.settings.window_transparency;
        let transparency_response =
            window_transparency_slider(ui, &mut self.settings.window_transparency);
        if transparency_response.changed() {
            let result = self
                .native_window
                .ok_or_else(|| "Could not access the native window for transparency.".to_owned());
            let result = result.and_then(|hwnd| {
                behavior::set_window_transparency(hwnd, self.settings.window_transparency)
            });

            if let Err(error) = result {
                self.settings.window_transparency = previous_transparency;
                push_unique_error(&mut self.errors, error);
            } else {
                remove_errors_containing(&mut self.errors, "transparency");
            }
        }
    }

    fn show_errors(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if !self.errors.is_empty() {
            ui.horizontal_top(|ui| {
                ui.label(
                    RichText::new("!")
                        .strong()
                        .color(Color32::from_rgb(248, 113, 113)),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(self.errors.join("\n"))
                            .size(12.5)
                            .color(Color32::from_rgb(248, 170, 170)),
                    )
                    .wrap(),
                );
            });
        }

        if let Some((pending, error)) = self.pending_resolution.clone() {
            if !self.errors.is_empty() {
                ui.add_space(5.0);
            }
            ui.horizontal_top(|ui| {
                ui.label(
                    RichText::new("!")
                        .strong()
                        .color(Color32::from_rgb(248, 113, 113)),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(error)
                            .size(12.5)
                            .color(Color32::from_rgb(248, 170, 170)),
                    )
                    .wrap(),
                );
            });
            ui.add_space(6.0);
            if animated_text_button(
                ui,
                "Retry resolution",
                Vec2::new(138.0, 30.0),
                AnimatedButtonTone::Secondary,
                false,
            )
            .clicked()
            {
                match self.apply_profile_resolution(pending) {
                    Ok(()) => {
                        self.settings.pending_resolution = None;
                        self.pending_resolution = None;
                        if let Err(error) = self.persist_mode_state(frame) {
                            self.settings.pending_resolution = Some(pending);
                            self.hold_pending_resolution(
                                pending,
                                format!(
                                    "The resolution was applied, but its completion could not be saved: {error}"
                                ),
                            );
                        }
                    }
                    Err(error) => {
                        self.settings.pending_resolution = Some(pending);
                        self.hold_pending_resolution(pending, error);
                    }
                }
                self.begin_fixed_size_settle(ui.ctx());
            }
        }
    }

    fn show_close_notice(&mut self, context: &egui::Context) {
        if !self.close_notice_open {
            return;
        }

        let accepted = egui::Modal::new(egui::Id::new("tray-close-notice"))
            .backdrop_color(Color32::from_black_alpha(196))
            .frame(
                Frame::new()
                    .fill(CARD)
                    .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.72)))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(24)),
            )
            .show(context, |ui| {
                ui.set_width(326.0);
                ui.vertical_centered(|ui| {
                    let (icon_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(44.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        icon_rect.center(),
                        21.0,
                        Color32::from_rgba_unmultiplied(112, 98, 255, 34),
                    );
                    ui.painter()
                        .circle_stroke(icon_rect.center(), 15.0, Stroke::new(1.5, ACCENT));
                    ui.painter().text(
                        icon_rect.center(),
                        Align2::CENTER_CENTER,
                        "i",
                        FontId::new(20.0, FontFamily::Proportional),
                        Color32::WHITE,
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Minimized to the tray")
                            .size(19.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "The application won't close, it will minimize to the system tray.",
                            )
                            .size(13.5)
                            .color(TEXT_MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(18.0);
                    let width = ui.available_width();
                    animated_text_button(
                        ui,
                        "OK",
                        Vec2::new(width, 40.0),
                        AnimatedButtonTone::Primary,
                        false,
                    )
                    .clicked()
                })
                .inner
            })
            .inner;

        if accepted {
            self.settings.tray_close_notice_acknowledged = true;
            self.close_notice_open = false;
            hide_to_tray(context);
        }
    }
}

fn app_fonts() -> egui::FontDefinitions {
    const FONT_NAME: &str = "Ubuntu-Light";

    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert(
        FONT_NAME.to_owned(),
        Arc::new(egui::FontData::from_static(
            epaint_default_fonts::UBUNTU_LIGHT,
        )),
    );
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts
            .families
            .get_mut(&family)
            .expect("egui defines every built-in font family")
            .push(FONT_NAME.to_owned());
    }
    fonts
}

fn configure_context(context: &egui::Context) {
    // No egui interaction/layout state is persistent. In particular, never
    // restore a scroll offset captured from an iconic 160x64 viewport.
    context.memory_mut(|memory| *memory = egui::Memory::default());

    // `set_fonts` queues the definitions in egui memory for the next pass, so
    // it must happen after the memory reset above.
    context.set_fonts(app_fonts());
    configure_style(context);
}

impl eframe::App for GuiApp {
    fn logic(&mut self, context: &egui::Context, frame: &mut eframe::Frame) {
        self.reapply_window_transparency_after_show(context, frame);

        if self.restore_after_crash {
            self.restore_after_crash = false;
            if self.settings.gaming_mode_active {
                self.toggle_mode(context, frame);
                if !self.settings.gaming_mode_active {
                    self.apps_note =
                        "Restored Desktop Mode after an interrupted switch.".to_owned();
                }
            }
        }

        let now = context.input(|input| input.time);

        while let Ok(command) = self.tray_commands.try_recv() {
            match command {
                TrayCommand::Open => {
                    // winit rewrites the extended window style while applying
                    // Visible(true), which removes WS_EX_LAYERED. Repair it on
                    // the following visible frame just as we do at startup.
                    self.window_transparency_reapply_pending = true;
                    context.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    context.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
                    context.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    request_fixed_window_size(context);
                    context.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.begin_fixed_size_settle(context);
                }
                TrayCommand::ToggleMode => self.request_mode_toggle(context, now),
                TrayCommand::ActivateModeWithoutResolution => {
                    self.request_mode_toggle_with_resolution(context, now, false);
                }
                TrayCommand::Profile(index) => {
                    // The menu item is only enabled in Desktop Mode, but a click can
                    // outlive a mode change or a deleted profile.
                    if !self.settings.gaming_mode_active
                        && self.mode_transition.is_none()
                        && index < self.settings.profiles.len()
                    {
                        self.select_profile(Some(index), frame);
                        self.request_mode_toggle(context, now);
                    }
                }
                TrayCommand::Taskbar => {
                    if self.settings.gaming_mode_active {
                        self.toggle_taskbar_access();
                    }
                }
                TrayCommand::Quit => {
                    match bgd_logic::quit_step(self.mode_transition.is_some(), self.cleanup_running)
                    {
                        bgd_logic::QuitStep::Wait => {
                            // Dropping it left Quit looking broken during the
                            // five seconds of "Quit other apps".
                            self.quit_after_busy = true;
                            self.toggle_after_cleanup = None;
                            const WAITING: &str = " Quitting when this finishes.";
                            if !self.apps_note.ends_with(WAITING) {
                                self.apps_note.push_str(WAITING);
                            }
                        }
                        bgd_logic::QuitStep::CancelSwitch => {
                            self.clear_mode_transition();
                            self.quit_from_tray(context, frame);
                        }
                        bgd_logic::QuitStep::Now => self.quit_from_tray(context, frame),
                    }
                }
            }
        }

        let dropped = context.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .find_map(|file| file.path.clone())
        });
        if let Some(path) = dropped {
            self.use_dropped_game(&path);
        }

        // Quitting the followed game ends Gaming Mode on its own.
        while let Ok(pid) = self.game_exits.try_recv() {
            match bgd_logic::game_exit_action(
                self.settings.gaming_mode_active,
                self.mode_transition.is_some() || self.cleanup_running,
                self.watched_pid,
                pid,
            ) {
                bgd_logic::ExitAction::Ignore => {}
                bgd_logic::ExitAction::Defer => self.deferred_game_exit = Some(pid),
                bgd_logic::ExitAction::StartRestore => {
                    self.watched_pid = None;
                    self.request_mode_toggle(context, now);
                }
            }
        }

        while let Ok(event) = self.shortcut_events.try_recv() {
            self.shortcut_finished(context, event);
        }

        while let Ok(outcome) = self.cleanup_reports.try_recv() {
            self.finish_cleanup(outcome);
        }
        if self.quit_after_busy {
            // Quitting restores Desktop Mode itself; a queued switch would only
            // be undone again.
            self.toggle_after_cleanup = None;
        }
        if !self.cleanup_running
            && let Some(change_resolution) = self.toggle_after_cleanup.take()
        {
            self.request_mode_toggle_with_resolution(context, now, change_resolution);
        }

        self.sync_session_boost(context, now);
        self.sync_exit_hotkey(context);
        while self.exit_presses.try_recv().is_ok() {
            // In Desktop Mode (opt-in) this starts the selected game's Gaming Mode.
            if bgd_logic::hotkey::press_switches_mode(
                self.settings.gaming_mode_active,
                self.settings.hotkey_enters_gaming,
                self.mode_transition.is_some(),
            ) {
                self.request_mode_toggle(context, now);
            }
        }

        // A resolution change nobody confirmed goes back by itself.
        if let Some(expires) = self
            .resolution_tool
            .trial
            .as_ref()
            .map(|trial| trial.expires)
        {
            if Instant::now() >= expires {
                self.end_resolution_trial(false);
                self.begin_fixed_size_settle(context);
            }
            context.request_repaint_after(Duration::from_millis(250));
        }

        let mut gaming_mode = self.settings.gaming_mode_active;

        if let Some(transition) = self.mode_transition {
            let phase = match transition {
                ModeTransitionState::EnterPressed(at) => bgd_logic::SwitchPhase::EnterPressed(at),
                ModeTransitionState::ApplyingGaming(at) => {
                    bgd_logic::SwitchPhase::ApplyingGaming(at)
                }
                ModeTransitionState::RestorePressed(at) => {
                    bgd_logic::SwitchPhase::RestorePressed(at)
                }
                ModeTransitionState::ApplyingDesktop(at) => {
                    bgd_logic::SwitchPhase::ApplyingDesktop(at)
                }
            };
            match bgd_logic::switch_step(
                gaming_mode,
                phase,
                now,
                MODE_BUTTON_CLICK_ANIMATION_SECONDS,
            ) {
                bgd_logic::SwitchStep::RepaintSoon => {
                    context.request_repaint_after(Duration::from_millis(16));
                }
                bgd_logic::SwitchStep::ShowActivating(clicked_at) => {
                    // Render "Activating..." before running the synchronous
                    // Windows actions on the following frame.
                    self.mode_transition = Some(ModeTransitionState::ApplyingGaming(clicked_at));
                    context.request_repaint();
                }
                bgd_logic::SwitchStep::ApplyGaming => {
                    self.clear_mode_transition();
                    self.toggle_mode(context, frame);
                    gaming_mode = self.settings.gaming_mode_active;
                    if gaming_mode {
                        self.launch_selected_game(context);
                    }
                }
                bgd_logic::SwitchStep::ShowRestoring(clicked_at) => {
                    // As with activation, render "Restoring..." before the
                    // synchronous restore work begins on the following frame.
                    self.mode_transition = Some(ModeTransitionState::ApplyingDesktop(clicked_at));
                    context.request_repaint();
                }
                bgd_logic::SwitchStep::ApplyDesktop => {
                    self.clear_mode_transition();
                    self.toggle_mode(context, frame);
                    gaming_mode = self.settings.gaming_mode_active;
                }
                bgd_logic::SwitchStep::Drop => self.clear_mode_transition(),
            }
        }

        if self.quit_after_busy && !self.cleanup_running {
            self.quit_after_busy = false;
            self.clear_mode_transition();
            self.quit_from_tray(context, frame);
            gaming_mode = self.settings.gaming_mode_active;
        }

        if let Some(pid) = self.deferred_game_exit.take() {
            match bgd_logic::game_exit_action(
                gaming_mode,
                self.mode_transition.is_some() || self.cleanup_running,
                self.watched_pid,
                pid,
            ) {
                bgd_logic::ExitAction::StartRestore => {
                    self.watched_pid = None;
                    self.request_mode_toggle(context, now);
                }
                bgd_logic::ExitAction::Defer => self.deferred_game_exit = Some(pid),
                bgd_logic::ExitAction::Ignore => {}
            }
        }

        let state = self.visual_state(gaming_mode);
        let tray_icon_state = self.desired_tray_icon_state(state, now);
        self.sync_tray_icon(tray_icon_state);
        self.sync_tray_menu(state);

        if self.fixed_size_settle_passes > 0 {
            request_fixed_window_size(context);
            self.fixed_size_settle_passes -= 1;
            context.request_repaint_after(Duration::from_millis(16));
        }

        let size_changed_while_visible = context.input(|input| {
            let viewport = input.viewport();
            viewport.minimized != Some(true)
                && viewport
                    .inner_rect
                    .is_some_and(|rect| !is_fixed_window_size(rect.size()))
        });
        if size_changed_while_visible {
            request_fixed_window_size(context);
        }

        let close_requested = context.input(|input| input.viewport().close_requested());

        if close_requested && !self.quitting {
            context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.request_close_to_tray(context);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // Register this before the controls so they keep interaction priority
        // over the full-window drag surface.
        let drag_response = ui.interact(
            ui.max_rect(),
            ui.make_persistent_id("window-drag-background"),
            egui::Sense::click_and_drag(),
        );
        if drag_response.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        let gaming_mode = self.settings.gaming_mode_active;
        let state = self.visual_state(gaming_mode);

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BACKGROUND).inner_margin(Margin {
                left: 24,
                right: 24,
                top: 32,
                // The compact window needs this space for the final card's
                // bottom padding and stroke, otherwise the scroll clip cuts it off.
                bottom: MAIN_BOTTOM_INSET,
            }))
            .show(ui, |ui| {
                self.show_mode_button(ui, state);
                if gaming_mode && (self.taskbar_access || self.taskbar_auto_hides()) {
                    ui.add_space(6.0);
                    let size = Vec2::new(ui.available_width(), 34.0);
                    let label = taskbar_access_label(self.taskbar_access);
                    if animated_text_button(ui, label, size, AnimatedButtonTone::Secondary, false)
                        .on_hover_text(
                            "Auto-hide keeps the taskbar out of the way in Gaming Mode. This shows it so you can reach the tray, clock and open apps, and hides it again when pressed once more or when Desktop Mode returns.",
                        )
                        .clicked()
                    {
                        self.toggle_taskbar_access();
                    }
                }
                if !self.errors.is_empty() || self.pending_resolution.is_some() {
                    ui.add_space(9.0);
                    self.show_errors(ui, frame);
                }
                ui.add_space(9.0);
                let height = ui.available_height();
                // The game on the left; the tools that work in either mode on the right.
                ui.columns_const(|[left, right]| {
                    main_column(left, "main-game", height, |ui| {
                        self.show_profile(ui, gaming_mode, frame);
                        ui.add_space(9.0);
                        self.show_gaming_options(ui, gaming_mode, frame);
                        if !gaming_mode {
                            self.sync_selected_profile();
                        }
                    });
                    main_column(right, "main-tools", height, |ui| {
                        self.show_other_apps(ui);
                        ui.add_space(9.0);
                        self.show_resolution_tool(ui, gaming_mode);
                        ui.add_space(9.0);
                        self.show_application_behavior(ui);
                    });
                });
            });

        if window_close_button(ui.ctx()) {
            self.request_close_to_tray(ui.ctx());
        }
        window_version_label(ui.ctx());

        self.show_close_notice(ui.ctx());
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        store_settings(storage, &self.settings);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Quitting while Gaming Mode is on must not leave apps frozen or the
        // work area shrunk until the next start. Displays changed in the Screen
        // resolution card go back to native, unless that is turned off, and a
        // change nobody confirmed always goes back.
        if self.settings.reset_resolution_on_quit {
            self.reset_resolution_tool();
        } else {
            self.end_resolution_trial(false);
        }
        let _ = boost::resume_all();
        let _ = perf::release();
        area::release();
        self.end_taskbar_access();
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn auto_save_interval(&self) -> Duration {
        Duration::from_secs(5)
    }
}

fn store_settings(storage: &mut dyn eframe::Storage, settings: &Settings) {
    // Migrate away from eframe's native geometry/UI persistence. These keys
    // may contain the 160x64 iconic size and its associated scroll state.
    storage.remove_string(EFRAME_WINDOW_STORAGE_KEY);
    storage.remove_string(EFRAME_MEMORY_STORAGE_KEY);
    eframe::set_value(storage, STORAGE_KEY, settings);
}

fn native_window_handle(window: &impl raw_window_handle::HasWindowHandle) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// What a background cleanup reports back to the UI thread.
enum CleanupOutcome {
    Quit(Result<boost::QuitReport, String>),
    Trim(Result<boost::MemoryReport, String>),
    Freeze {
        result: Result<usize, String>,
        auto: bool,
    },
}

fn push_unique_error(errors: &mut Vec<String>, error: String) {
    if !errors.contains(&error) {
        crate::journal::error(&error);
    }
    bgd_logic::push_unique(errors, error);
}

fn remove_errors_containing(errors: &mut Vec<String>, fragment: &str) {
    errors.retain(|error| !error.contains(fragment));
}

fn app_count(count: usize) -> String {
    format!("{count} app{}", if count == 1 { "" } else { "s" })
}

fn quit_note(report: &boost::QuitReport) -> String {
    if report.closed == 0 && report.forced == 0 && report.left.is_empty() {
        return "No other apps to close.".to_owned();
    }
    let mut note = format!("Closed {}", app_count(report.closed + report.forced));
    if report.forced > 0 {
        note.push_str(&format!(", {} by force", report.forced));
    }
    note.push('.');
    if !report.left.is_empty() {
        note.push_str(&format!(" Could not close: {}.", report.left.join(", ")));
    }
    note
}

/// What a memory trim achieved, with the memory Windows could hand out at once.
fn memory_note(report: &boost::MemoryReport) -> String {
    let gigabytes = |bytes: u64| format!("{:.1} GB", bytes as f64 / 1_073_741_824.0);
    if report.trimmed == 0 {
        return "No other programs to trim.".to_owned();
    }
    format!(
        "Trimmed {} processes. Memory ready for the game: {} to {}.",
        report.trimmed,
        gigabytes(report.before),
        gigabytes(report.after)
    )
}

fn request_fixed_window_size(context: &egui::Context) {
    let size = Vec2::from(WINDOW_SIZE);
    context.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(size));
    context.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(size));
    context.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
    context.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
}

fn hide_to_tray(context: &egui::Context) {
    // A tray-hidden window is explicitly restored out of the iconic state so
    // Windows cannot retain the 160x64 minimized geometry. Visibility alone
    // removes it from the taskbar; ordinary native minimization is untouched.
    context.send_viewport_cmd(egui::ViewportCommand::Visible(false));
    context.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
}

fn is_fixed_window_size(size: Vec2) -> bool {
    const EPSILON: f32 = 0.5;
    let expected = Vec2::from(WINDOW_SIZE);
    (size.x - expected.x).abs() <= EPSILON && (size.y - expected.y).abs() <= EPSILON
}

fn configure_style(context: &egui::Context) {
    context.options_mut(|options| options.zoom_with_keyboard = false);
    context.set_zoom_factor(1.0);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = CARD;
    visuals.extreme_bg_color = Color32::from_rgb(10, 13, 20);
    visuals.faint_bg_color = Color32::from_rgb(28, 34, 46);
    visuals.selection.bg_fill = ACCENT;
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(50, 58, 78);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.bg_fill = ACCENT_HOVER;
    visuals.widgets.open.corner_radius = CornerRadius::same(8);
    context.set_visuals(visuals);

    context.style_mut_of(egui::Theme::Dark, |style| {
        style.animation_time = 0.18;
        style.spacing.item_spacing = Vec2::new(10.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 8.0);
        style.spacing.interact_size = Vec2::new(32.0, 28.0);
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        );
    });
}

/// One tray menu label per saved game; `&` is doubled so it is not read as an accelerator.
fn tray_profile_labels(profiles: &[GameProfile]) -> Vec<String> {
    profiles
        .iter()
        .enumerate()
        .map(|(index, profile)| profile_label(profile, index).replace('&', "&&"))
        .collect()
}

/// The tray's saved-game entries; clicking one starts Gaming Mode for it.
fn tray_profile_items(labels: &[String], enabled: bool) -> Vec<CheckMenuItem> {
    if labels.is_empty() {
        return vec![CheckMenuItem::with_id(
            TRAY_NO_PROFILES_ID,
            "No saved games yet",
            false,
            false,
            None,
        )];
    }
    labels
        .iter()
        .enumerate()
        .map(|(index, label)| {
            CheckMenuItem::with_id(
                format!("{TRAY_PROFILE_ID_PREFIX}{index}"),
                tray_profile_text(label),
                enabled,
                false,
                None,
            )
        })
        .collect()
}

/// The selected saved game carries the tray check mark.
fn tray_profile_checked(index: usize, selected: Option<usize>) -> bool {
    selected == Some(index)
}

/// A saved game's tray entry says what a click does: select it and switch.
fn tray_profile_text(label: &str) -> String {
    format!("Gaming Mode for {label}")
}

const fn taskbar_access_label(shown: bool) -> &'static str {
    if shown {
        "Hide taskbar again"
    } else {
        "Show taskbar"
    }
}

fn tray_profile_index(id: &str) -> Option<usize> {
    id.strip_prefix(TRAY_PROFILE_ID_PREFIX)?.parse().ok()
}

fn create_tray(
    context: &egui::Context,
    icon_state: TrayIconState,
    mode_state: ModeVisualState,
    profile_labels: &[String],
) -> Result<(TrayIcon, TrayMenuItems, Receiver<TrayCommand>), Box<dyn Error + Send + Sync>> {
    let menu = Menu::new();
    let open_item = MenuItem::new("Open", true, None);
    let profile_items = tray_profile_items(
        profile_labels,
        matches!(mode_state, ModeVisualState::Desktop),
    );
    let profile_separator = PredefinedMenuItem::separator();
    let (mode_label, mode_enabled) = tray_mode_menu_presentation(mode_state);
    let mode_item = MenuItem::new(mode_label, mode_enabled, None);
    let mode_without_resolution_item = MenuItem::new(
        "Activate without resolution",
        matches!(mode_state, ModeVisualState::Desktop),
        None,
    );
    let taskbar_item = MenuItem::new(
        taskbar_access_label(false),
        matches!(mode_state, ModeVisualState::Gaming),
        None,
    );
    let open_separator = PredefinedMenuItem::separator();
    let quit_separator = PredefinedMenuItem::separator();
    let quit_item = MenuItem::new("Quit", true, None);
    menu.append(&open_item)?;
    menu.append(&open_separator)?;
    for item in &profile_items {
        menu.append(item)?;
    }
    menu.append(&profile_separator)?;
    menu.append(&mode_item)?;
    menu.append(&mode_without_resolution_item)?;
    menu.append(&taskbar_item)?;
    menu.append(&quit_separator)?;
    menu.append(&quit_item)?;
    unsafe {
        SetMenuDefaultItem(
            HMENU(menu.hpopupmenu() as *mut core::ffi::c_void),
            TRAY_OPEN_MENU_POSITION,
            1,
        )?;
    }

    let tray_icon = TrayIconBuilder::new()
        .with_tooltip(APP_TITLE)
        .with_icon(tray_status_icon(icon_state)?)
        .with_menu(Box::new(menu.clone()))
        .with_menu_on_left_click(true)
        .with_menu_on_right_click(true)
        .build()?;

    let (sender, receiver) = mpsc::channel();

    let open_id = open_item.id().clone();
    let mode_id = mode_item.id().clone();
    let mode_without_resolution_id = mode_without_resolution_item.id().clone();
    let taskbar_id = taskbar_item.id().clone();
    let quit_id = quit_item.id().clone();
    let menu_sender = sender.clone();
    let menu_context = context.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let command = if event.id == open_id {
            Some(TrayCommand::Open)
        } else if event.id == mode_id {
            Some(TrayCommand::ToggleMode)
        } else if event.id == mode_without_resolution_id {
            Some(TrayCommand::ActivateModeWithoutResolution)
        } else if event.id == taskbar_id {
            Some(TrayCommand::Taskbar)
        } else if event.id == quit_id {
            Some(TrayCommand::Quit)
        } else {
            tray_profile_index(&event.id.0).map(TrayCommand::Profile)
        };

        if let Some(command) = command {
            let _ = menu_sender.send(command);
            menu_context.request_repaint();
        }
    }));

    let tray_context = context.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if matches!(
            event,
            TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        ) {
            let _ = sender.send(tray_default_command());
            tray_context.request_repaint();
        }
    }));

    Ok((
        tray_icon,
        TrayMenuItems {
            menu,
            profiles: profile_items,
            mode: mode_item,
            mode_without_resolution: mode_without_resolution_item,
            taskbar: taskbar_item,
        },
        receiver,
    ))
}

fn tray_status_icon(state: TrayIconState) -> Result<Icon, Box<dyn Error + Send + Sync>> {
    let bytes = match state {
        TrayIconState::Desktop => include_bytes!("../assets/runtime/tray-desktop.png").as_slice(),
        TrayIconState::ActivatingBright => {
            include_bytes!("../assets/runtime/tray-activating.png").as_slice()
        }
        TrayIconState::ActivatingDim => {
            include_bytes!("../assets/runtime/tray-activating-dim.png").as_slice()
        }
        TrayIconState::Gaming => include_bytes!("../assets/runtime/tray-gaming.png").as_slice(),
    };
    let image = decode_png(bytes)?;
    let (width, height) = image.dimensions();
    Ok(Icon::from_rgba(image.into_raw(), width, height)?)
}

fn gaming_resolution_combo_box(
    ui: &mut egui::Ui,
    id_salt: &str,
    resolutions: &[Resolution],
    available_resolutions: &[Resolution],
    native: Option<Resolution>,
    selection: &mut Option<Resolution>,
) {
    if resolutions.is_empty() {
        Frame::new()
            .fill(Color32::from_rgb(14, 18, 28))
            .stroke(Stroke::new(1.0, CARD_BORDER))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("No display modes available")
                        .size(12.5)
                        .color(Color32::from_rgb(248, 113, 113)),
                );
            });
        return;
    }

    let selected_text = selection.map_or_else(
        || "Select a resolution".to_owned(),
        |resolution| {
            resolution_picker_label(
                resolution,
                available_resolutions.contains(&resolution),
                native,
            )
        },
    );

    ui.scope(|ui| {
        style_resolution_combo(ui);
        egui::ComboBox::from_id_salt(id_salt)
            .width(ui.available_width())
            .selected_text(
                RichText::new(selected_text)
                    .size(13.5)
                    .color(Color32::WHITE),
            )
            .popup_style(resolution_combo_popup_style())
            .icon(|ui, rect, visuals, is_open| {
                let half_width = rect.width() * 0.32;
                let half_height = rect.height() * 0.18;
                let center = rect.center();
                let stroke = Stroke::new(
                    1.7,
                    if is_open {
                        ACCENT_HOVER
                    } else {
                        visuals.fg_stroke.color
                    },
                );
                let points = if is_open {
                    [
                        center + Vec2::new(-half_width, half_height),
                        center + Vec2::new(0.0, -half_height),
                        center + Vec2::new(half_width, half_height),
                    ]
                } else {
                    [
                        center + Vec2::new(-half_width, -half_height),
                        center + Vec2::new(0.0, half_height),
                        center + Vec2::new(half_width, -half_height),
                    ]
                };
                ui.painter().line_segment([points[0], points[1]], stroke);
                ui.painter().line_segment([points[1], points[2]], stroke);
            })
            .show_ui(ui, |ui| {
                for resolution in resolutions.iter().copied() {
                    let available = available_resolutions.contains(&resolution);
                    let label = resolution_picker_label(resolution, available, native);
                    ui.add_enabled_ui(available, |ui| {
                        ui.selectable_value(selection, Some(resolution), label);
                    });
                }
            });
    });
}

const AREA_PREVIEW_MAX_HEIGHT: f32 = 120.0;
const AREA_HANDLE: f32 = 14.0;

/// The Gaming card's position presets plus, once one is picked, its editor.
fn screen_area_controls(
    ui: &mut egui::Ui,
    area: &mut area::ScreenArea,
    monitor: display::Bounds,
    chosen: Option<Resolution>,
) {
    ui.add_space(6.0);
    let preferred = chosen.map_or((monitor.width, monitor.height), |resolution| {
        (resolution.width, resolution.height)
    });
    placement_row(ui, area, monitor, preferred);
    if area.is_active() {
        area_editor(ui, area, monitor);
        ui.add_space(2.0);
        ui.label(
            RichText::new("The monitor keeps its native mode; the rest of it is covered in black.")
                .size(12.0)
                .color(TEXT_MUTED),
        );
    }
}

/// Placement presets; a first area starts at `preferred`.
fn placement_row(
    ui: &mut egui::Ui,
    area: &mut area::ScreenArea,
    monitor: display::Bounds,
    preferred: (u32, u32),
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Position").size(12.5).color(TEXT_MUTED));
        for placement in area::Placement::ALL {
            if ui
                .selectable_label(area.placement == placement, placement.label())
                .clicked()
            {
                area.select(placement, monitor, preferred);
            }
        }
    });
}

/// An exact size (and offset, for Custom) to type or drag, and a to-scale
/// monitor whose area can be dragged to move it and pulled by its corner to
/// resize it.
fn area_editor(ui: &mut egui::Ui, area: &mut area::ScreenArea, monitor: display::Bounds) {
    let (mut width, mut height) = area.size_on(monitor);
    let (mut x, mut y) = area.offset_on(monitor);
    let custom = area.placement == area::Placement::Custom;
    ui.horizontal(|ui| {
        let sizes = area::MIN_SIZE.min(monitor.width)..=monitor.width;
        ui.add(
            egui::DragValue::new(&mut width)
                .range(sizes)
                .speed(4)
                .prefix("W "),
        );
        let sizes = area::MIN_SIZE.min(monitor.height)..=monitor.height;
        ui.add(
            egui::DragValue::new(&mut height)
                .range(sizes)
                .speed(4)
                .prefix("H "),
        );
        if custom {
            let free_x = (monitor.width - width.min(monitor.width)) as i32;
            let free_y = (monitor.height - height.min(monitor.height)) as i32;
            ui.add(
                egui::DragValue::new(&mut x)
                    .range(0..=free_x)
                    .speed(4)
                    .prefix("X "),
            );
            ui.add(
                egui::DragValue::new(&mut y)
                    .range(0..=free_y)
                    .speed(4)
                    .prefix("Y "),
            );
        }
    });
    (area.width, area.height) = (width, height);
    if custom {
        (area.x, area.y) = (x, y);
    }

    ui.add_space(4.0);
    area_preview(ui, area, monitor);
}

fn area_preview(ui: &mut egui::Ui, area: &mut area::ScreenArea, monitor: display::Bounds) {
    let scale = (ui.available_width() / monitor.width as f32)
        .min(AREA_PREVIEW_MAX_HEIGHT / monitor.height as f32);
    let size = Vec2::new(monitor.width as f32, monitor.height as f32) * scale;
    let (row, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), size.y),
        egui::Sense::hover(),
    );
    let screen = egui::Rect::from_center_size(row.center(), size);

    let (width, height) = area.size_on(monitor);
    let (x, y) = area.offset_on(monitor);
    let rect = egui::Rect::from_min_size(
        screen.min + Vec2::new(x as f32, y as f32) * scale,
        Vec2::new(width as f32, height as f32) * scale,
    );
    let handle_rect = egui::Rect::from_min_size(
        rect.right_bottom() - Vec2::splat(AREA_HANDLE),
        Vec2::splat(AREA_HANDLE),
    );
    // Registered last, so the corner wins over the body underneath it.
    let body = ui
        .interact(
            rect,
            ui.make_persistent_id("area-body"),
            egui::Sense::drag(),
        )
        .on_hover_cursor(egui::CursorIcon::Grab);
    let handle = ui
        .interact(
            handle_rect,
            ui.make_persistent_id("area-handle"),
            egui::Sense::drag(),
        )
        .on_hover_cursor(egui::CursorIcon::ResizeNwSe);

    if handle.dragged() {
        let delta = handle.drag_delta() / scale;
        let min_width = area::MIN_SIZE.min(monitor.width) as f32;
        let min_height = area::MIN_SIZE.min(monitor.height) as f32;
        area.width = (width as f32 + delta.x)
            .clamp(min_width, (monitor.width as i32 - x) as f32)
            .round() as u32;
        area.height = (height as f32 + delta.y)
            .clamp(min_height, (monitor.height as i32 - y) as f32)
            .round() as u32;
    } else if body.dragged() {
        let delta = body.drag_delta() / scale;
        let preferred = (width, height);
        area.select(area::Placement::Custom, monitor, preferred);
        area.x = (x as f32 + delta.x)
            .round()
            .clamp(0.0, (monitor.width - width) as f32) as i32;
        area.y = (y as f32 + delta.y)
            .round()
            .clamp(0.0, (monitor.height - height) as f32) as i32;
    }

    let painter = ui.painter();
    painter.rect(
        screen,
        CornerRadius::same(3),
        Color32::BLACK,
        Stroke::new(1.0, CARD_BORDER),
        StrokeKind::Inside,
    );
    painter.rect(
        rect,
        CornerRadius::same(2),
        Color32::from_rgba_unmultiplied(112, 98, 255, 90),
        Stroke::new(1.5, ACCENT_HOVER),
        StrokeKind::Inside,
    );
    painter.rect_filled(handle_rect.shrink(2.0), CornerRadius::same(2), ACCENT_HOVER);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        format!("{width}×{height}"),
        FontId::proportional(12.0),
        Color32::WHITE,
    );
}

fn gaming_output_combo_box(
    ui: &mut egui::Ui,
    devices: &[OutputDevice],
    selection: &mut Option<String>,
) {
    let selected_text = selection.as_ref().map_or_else(
        || "Select an output device".to_owned(),
        |selected| {
            devices
                .iter()
                .find(|device| &device.id == selected)
                .map(|device| device.name.clone())
                .unwrap_or_else(|| "Selected device (unavailable)".to_owned())
        },
    );

    ui.scope(|ui| {
        style_resolution_combo(ui);
        egui::ComboBox::from_id_salt("gaming-output-combo")
            .width(ui.available_width())
            .selected_text(
                RichText::new(selected_text)
                    .size(13.5)
                    .color(Color32::WHITE),
            )
            .popup_style(resolution_combo_popup_style())
            .show_ui(ui, |ui| {
                for device in devices {
                    ui.selectable_value(selection, Some(device.id.clone()), &device.name);
                }
            });
    });
}

fn style_resolution_combo(ui: &mut egui::Ui) {
    ui.spacing_mut().button_padding = Vec2::new(12.0, 8.0);
    let widgets = &mut ui.visuals_mut().widgets;

    widgets.inactive.weak_bg_fill = Color32::from_rgb(14, 18, 28);
    widgets.inactive.bg_stroke = Stroke::new(1.0, CARD_BORDER);
    widgets.inactive.corner_radius = CornerRadius::same(8);
    widgets.inactive.fg_stroke = Stroke::new(1.2, TEXT_MUTED);

    widgets.hovered.weak_bg_fill = Color32::from_rgb(29, 33, 50);
    widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    widgets.hovered.corner_radius = CornerRadius::same(8);
    widgets.hovered.fg_stroke = Stroke::new(1.4, Color32::WHITE);

    widgets.active.weak_bg_fill = Color32::from_rgb(39, 34, 79);
    widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_HOVER);
    widgets.active.corner_radius = CornerRadius::same(8);
    widgets.active.fg_stroke = Stroke::new(1.4, Color32::WHITE);

    widgets.open = widgets.active;
}

fn resolution_combo_popup_style() -> egui::style::StyleModifier {
    egui::style::StyleModifier::new(|style| {
        style.spacing.item_spacing.y = 3.0;
        style.visuals.window_fill = Color32::from_rgb(14, 18, 28);
        style.visuals.window_stroke = Stroke::new(1.0, ACCENT.gamma_multiply(0.72));
        style.visuals.menu_corner_radius = CornerRadius::same(8);
        style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(39, 34, 79);
        style.visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        style.visuals.widgets.active.weak_bg_fill = Color32::from_rgb(48, 41, 99);
        style.visuals.widgets.active.corner_radius = CornerRadius::same(6);
        style.visuals.selection.bg_fill = ACCENT.gamma_multiply(0.72);
        style.visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    })
}

fn resolution_picker_label(
    resolution: Resolution,
    available: bool,
    native: Option<Resolution>,
) -> String {
    if native == Some(resolution) {
        format!("{resolution} (native)")
    } else if !available {
        format!("{resolution} (unavailable)")
    } else {
        resolution.to_string()
    }
}

/// Sets one monitor to a resolution (and refresh rate, when given) and checks Windows kept it.
fn change_mode(
    device: Option<&str>,
    target: Resolution,
    refresh: Option<u32>,
) -> Result<(), String> {
    match display::set_mode(device, target, refresh) {
        Ok(ChangeOutcome::Applied) => {
            let applied = display::current(device)
                .map_err(|error| format!("Could not verify {target}: {error}"))?;
            if !mode_differs(applied, target, refresh) {
                Ok(())
            } else {
                Err(format!(
                    "Windows kept the display at {applied} instead of the requested {target} mode."
                ))
            }
        }
        Ok(ChangeOutcome::RestartRequired) => Err(format!(
            "Windows accepted {target}, but a restart is required before it can be used."
        )),
        Err(error) => Err(format!("Could not apply {target}: {error}")),
    }
}

fn main_column(ui: &mut egui::Ui, id: &str, height: f32, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(height)
        .auto_shrink([false, false])
        // A minimized native window can briefly report a zero-sized
        // viewport and make egui animate a stale scrollbar on restore.
        // Keep scrolling available for small screens without showing
        // that transient outer-page bar.
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(15))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn accent_checkbox(ui: &mut egui::Ui, checked: &mut bool, label: &str) -> egui::Response {
    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), egui::Sense::click());

    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }

    let selected = *checked;
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), selected, label)
    });

    if ui.is_rect_visible(rect) {
        let context = ui.ctx();
        let checked_t = context.animate_bool_with_time(response.id.with("checked"), selected, 0.18);
        let hover_t =
            context.animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.15);
        let press_t = context.animate_bool_with_time(
            response.id.with("press"),
            response.is_pointer_button_down_on(),
            0.10,
        );
        let enabled_alpha = if ui.is_enabled() {
            1.0
        } else {
            ui.visuals().disabled_alpha()
        };
        let painter = ui.painter().with_clip_rect(rect);

        if hover_t > 0.0 {
            painter.rect_filled(
                rect,
                CornerRadius::same(6),
                Color32::from_rgba_unmultiplied(112, 98, 255, (18.0 * hover_t) as u8),
            );
        }

        let icon_center = egui::pos2(rect.left() + 10.0, rect.center().y);
        let icon_rect =
            egui::Rect::from_center_size(icon_center, Vec2::splat(18.0)).shrink(press_t * 0.8);
        let unchecked = Color32::from_rgb(35, 42, 56);
        let fill = mix_color(unchecked, ACCENT, checked_t).gamma_multiply(enabled_alpha);
        let border = mix_color(CARD_BORDER, ACCENT_HOVER, checked_t).gamma_multiply(enabled_alpha);
        painter.rect(
            icon_rect,
            CornerRadius::same(5),
            fill,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );

        if checked_t > 0.0 {
            let p0 = egui::pos2(icon_rect.left() + 4.0, icon_rect.center().y);
            let p1 = egui::pos2(icon_rect.left() + 7.5, icon_rect.bottom() - 4.5);
            let p2 = egui::pos2(icon_rect.right() - 3.5, icon_rect.top() + 4.0);
            let points = if checked_t < 0.48 {
                vec![p0, p0.lerp(p1, checked_t / 0.48)]
            } else {
                vec![p0, p1, p1.lerp(p2, (checked_t - 0.48) / 0.52)]
            };
            painter.add(egui::Shape::line(
                points,
                Stroke::new(2.0, Color32::WHITE.gamma_multiply(enabled_alpha)),
            ));
        }

        painter.text(
            egui::pos2(rect.left() + 30.0, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::new(14.0, FontFamily::Proportional),
            Color32::WHITE.gamma_multiply(enabled_alpha),
        );
    }

    response
}

fn window_transparency_slider(ui: &mut egui::Ui, transparency: &mut u8) -> egui::Response {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(width, TRANSPARENCY_CONTROL_HEIGHT),
        egui::Sense::hover(),
    );
    let slider_rect = egui::Rect::from_min_max(
        egui::pos2(rect.left(), rect.top() + 28.0),
        rect.right_bottom(),
    );
    let badge_rect = egui::Rect::from_min_size(
        egui::pos2(rect.right() - 52.0, rect.top()),
        Vec2::new(52.0, 24.0),
    );
    let label_rect = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(badge_rect.left() - 8.0, badge_rect.bottom()),
    );
    let mut label_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(label_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let label_response = label_ui.label("Window transparency");
    let mut slider_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(slider_rect)
            .layout(Layout::top_down(Align::LEFT)),
    );

    slider_ui.spacing_mut().slider_width = slider_rect.width();
    slider_ui.spacing_mut().slider_rail_height = 12.0;
    slider_ui.spacing_mut().interact_size.y = slider_rect.height();
    {
        let visuals = slider_ui.visuals_mut();
        visuals.selection.bg_fill = ACCENT;
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(34, 41, 56);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.5, ACCENT.gamma_multiply(0.72));
        visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
        visuals.widgets.hovered.bg_fill = ACCENT_HOVER;
        visuals.widgets.hovered.fg_stroke = Stroke::new(2.0, Color32::WHITE);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
        visuals.widgets.active.bg_fill = ACCENT;
        visuals.widgets.active.fg_stroke = Stroke::new(2.0, Color32::WHITE);
        visuals.widgets.active.corner_radius = CornerRadius::same(8);
    }

    let response = slider_ui
        .add(
            egui::Slider::new(transparency, 0..=behavior::MAX_TRANSPARENCY_PERCENT)
                .show_value(false)
                .trailing_fill(true)
                .handle_shape(egui::style::HandleShape::Circle),
        )
        .labelled_by(label_response.id);

    let hover_t = ui.ctx().animate_bool_with_time(
        response.id.with("header-hover"),
        response.hovered() || response.has_focus(),
        0.16,
    );
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect(
        badge_rect,
        CornerRadius::same(12),
        color_with_alpha(ACCENT, (24.0 + 22.0 * hover_t) as u8),
        Stroke::new(
            1.0,
            color_with_alpha(ACCENT_HOVER, (80.0 + 64.0 * hover_t) as u8),
        ),
        StrokeKind::Inside,
    );
    painter.text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        format!("{transparency}%"),
        FontId::new(12.0, FontFamily::Proportional),
        mix_color(TEXT_MUTED, Color32::WHITE, 0.45 + hover_t * 0.55),
    );

    response
        .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
        .on_hover_text("0% is opaque; the safety limit is 80% transparency")
}

fn running_app_label(app: &game::RunningApp) -> String {
    let file = app
        .exe
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let label = format!("{file} — {}", app.title);
    match label.char_indices().nth(56) {
        Some((end, _)) => format!("{}…", &label[..end]),
        None => label,
    }
}

fn mode_status_description(state: ModeVisualState) -> String {
    match state {
        ModeVisualState::Desktop | ModeVisualState::EnterPressed => {
            "Desktop mode is active".to_owned()
        }
        ModeVisualState::Activating => "Gaming mode is activating".to_owned(),
        ModeVisualState::Gaming | ModeVisualState::RestorePressed => {
            "Gaming mode is active".to_owned()
        }
        ModeVisualState::Restoring => "Desktop mode is restoring".to_owned(),
    }
}

fn animated_text_button(
    ui: &mut egui::Ui,
    label: &str,
    size: Vec2,
    tone: AnimatedButtonTone,
    spinner: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));

    if ui.is_rect_visible(rect) {
        let context = ui.ctx();
        let hover_t =
            context.animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.16);
        let press_t = context.animate_bool_with_time(
            response.id.with("press"),
            response.is_pointer_button_down_on(),
            0.10,
        );
        let visual_rect = rect.shrink(press_t * 1.35);
        let (base, hover, stroke, font_size) = match tone {
            AnimatedButtonTone::Primary => {
                (ACCENT, ACCENT_HOVER, ACCENT.gamma_multiply(1.25), 16.0)
            }
            AnimatedButtonTone::Secondary => (
                Color32::from_rgb(31, 38, 52),
                Color32::from_rgb(47, 55, 74),
                CARD_BORDER,
                13.0,
            ),
        };
        let mut fill = mix_color(base, hover, hover_t);
        if !ui.is_enabled() {
            fill = fill.gamma_multiply(0.82);
        }
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect(
            visual_rect,
            CornerRadius::same(if matches!(tone, AnimatedButtonTone::Primary) {
                10
            } else {
                8
            }),
            fill,
            Stroke::new(1.0, stroke.gamma_multiply(0.82 + 0.18 * hover_t)),
            StrokeKind::Inside,
        );

        let text_color = if ui.is_enabled() {
            Color32::WHITE
        } else {
            Color32::WHITE.gamma_multiply(0.82)
        };
        let font = FontId::new(font_size, FontFamily::Proportional);
        if spinner {
            let galley = painter.layout_no_wrap(label.to_owned(), font.clone(), text_color);
            let spinner_size = 18.0;
            let gap = 9.0;
            let total_width = spinner_size + gap + galley.size().x;
            let left = visual_rect.center().x - total_width * 0.5;
            let spinner_rect = egui::Rect::from_min_size(
                egui::pos2(left, visual_rect.center().y - spinner_size * 0.5),
                Vec2::splat(spinner_size),
            );
            egui::Spinner::new()
                .size(spinner_size)
                .color(text_color)
                .paint_at(ui, spinner_rect);
            painter.galley(
                egui::pos2(
                    left + spinner_size + gap,
                    visual_rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                text_color,
            );
        } else {
            painter.text(
                visual_rect.center(),
                Align2::CENTER_CENTER,
                label,
                font,
                text_color,
            );
        }
    }

    response
}

fn animated_close_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), "Close"));

    if ui.is_rect_visible(rect) {
        let hover_t =
            ui.ctx()
                .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.16);
        let press_t = ui.ctx().animate_bool_with_time(
            response.id.with("press"),
            response.is_pointer_button_down_on(),
            0.10,
        );
        let visual_rect = rect.shrink(press_t * 1.1);
        ui.painter().rect(
            visual_rect,
            CornerRadius::same(8),
            Color32::from_rgba_unmultiplied(112, 98, 255, (18.0 + 54.0 * hover_t) as u8),
            Stroke::new(
                1.0,
                color_with_alpha(ACCENT_HOVER, (68.0 + 92.0 * hover_t) as u8),
            ),
            StrokeKind::Inside,
        );
        let half = 4.2 - press_t * 0.45;
        let color = mix_color(TEXT_MUTED, Color32::WHITE, hover_t);
        ui.painter().line_segment(
            [
                visual_rect.center() - Vec2::splat(half),
                visual_rect.center() + Vec2::splat(half),
            ],
            Stroke::new(1.7, color),
        );
        ui.painter().line_segment(
            [
                visual_rect.center() + Vec2::new(-half, half),
                visual_rect.center() + Vec2::new(half, -half),
            ],
            Stroke::new(1.7, color),
        );
    }

    response.on_hover_text("Minimize to the system tray")
}

fn window_close_button(context: &egui::Context) -> bool {
    egui::Area::new(egui::Id::new("window-close-button"))
        .anchor(Align2::RIGHT_TOP, Vec2::new(-8.0, 8.0))
        .order(egui::Order::Foreground)
        .movable(false)
        .show(context, animated_close_button)
        .inner
        .clicked()
}

fn window_version_label(context: &egui::Context) {
    egui::Area::new(egui::Id::new("window-version"))
        .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-8.0, -4.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .movable(false)
        .show(context, |ui| {
            ui.label(
                RichText::new(APP_VERSION)
                    .size(10.5)
                    .color(color_with_alpha(TEXT_MUTED, 150)),
            );
        });
}

fn activating_tray_icon_state(elapsed: f64) -> TrayIconState {
    let phase = (elapsed.max(0.0) / TRAY_BLINK_HALF_PERIOD_SECONDS).floor() as u64;
    if phase.is_multiple_of(2) {
        TrayIconState::ActivatingBright
    } else {
        TrayIconState::ActivatingDim
    }
}

fn tray_mode_menu_presentation(state: ModeVisualState) -> (String, bool) {
    match state {
        ModeVisualState::Desktop => ("Activate Gaming Mode".to_owned(), true),
        ModeVisualState::EnterPressed => ("Activate Gaming Mode".to_owned(), false),
        ModeVisualState::Activating => ("Activating…".to_owned(), false),
        ModeVisualState::Gaming => ("Restore Desktop Mode".to_owned(), true),
        ModeVisualState::RestorePressed => ("Restore Desktop Mode".to_owned(), false),
        ModeVisualState::Restoring => ("Restoring…".to_owned(), false),
    }
}

/// The tray tooltip says which mode is on, and how to leave Gaming Mode from a
/// full-screen game.
fn hotkey_in_use_message(keys: &str) -> String {
    format!(
        "{keys} is in use by another app, so it cannot restore the desktop. Choose another restore hotkey or use the tray icon."
    )
}

fn tray_tooltip(state: ModeVisualState, hotkey: Option<&str>) -> String {
    let status = match state {
        ModeVisualState::Desktop | ModeVisualState::EnterPressed => match hotkey {
            Some(keys) => format!("Desktop Mode ({keys} starts Gaming Mode)"),
            None => "Desktop Mode".to_owned(),
        },
        ModeVisualState::Activating => "switching to Gaming Mode…".to_owned(),
        ModeVisualState::Gaming | ModeVisualState::RestorePressed if hotkey.is_some() => {
            format!(
                "Gaming Mode ({} restores the desktop)",
                hotkey.unwrap_or_default()
            )
        }
        ModeVisualState::Gaming | ModeVisualState::RestorePressed => "Gaming Mode".to_owned(),
        ModeVisualState::Restoring => "restoring Desktop Mode…".to_owned(),
    };
    format!("{APP_TITLE}: {status}")
}

const fn tray_default_command() -> TrayCommand {
    TrayCommand::Open
}

fn mode_button_presentation(state: ModeVisualState) -> (String, bool) {
    match state {
        ModeVisualState::Desktop | ModeVisualState::EnterPressed => {
            ("Activate gaming mode".to_owned(), false)
        }
        ModeVisualState::Activating => ("Activating...".to_owned(), true),
        ModeVisualState::Gaming | ModeVisualState::RestorePressed => {
            ("Restore desktop mode".to_owned(), false)
        }
        ModeVisualState::Restoring => ("Restoring...".to_owned(), false),
    }
}

fn mode_button_enabled(state: ModeVisualState) -> bool {
    matches!(state, ModeVisualState::Desktop | ModeVisualState::Gaming)
}

fn mix_color(left: Color32, right: Color32, amount: f32) -> Color32 {
    egui::lerp(
        egui::Rgba::from(left)..=egui::Rgba::from(right),
        amount.clamp(0.0, 1.0),
    )
    .into()
}

fn color_with_alpha(color: Color32, alpha: u8) -> Color32 {
    let [red, green, blue, _] = color.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(red, green, blue, alpha)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgd_logic::model::OutputSnapshot;

    #[derive(Default)]
    struct MemoryStorage(std::collections::HashMap<String, String>);

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn missing_desktop_profile_captures_the_current_resolution_on_first_start() {
        let mut profile = None;

        initialize_profile(&mut profile, Resolution::new(1920, 1080));

        assert_eq!(profile, Some(Resolution::new(1920, 1080)));
    }

    #[test]
    fn captured_desktop_profile_is_not_overwritten_on_later_starts() {
        let current = Resolution::new(1920, 1080);
        let saved = Resolution::new(2560, 1440);
        let mut profile = Some(saved);

        initialize_profile(&mut profile, current);

        assert_eq!(profile, Some(saved));
    }

    #[test]
    fn resolutions_taller_than_native_are_rejected() {
        let native = Some(Resolution::new(2560, 1440));

        assert!(resolution_is_allowed(Resolution::new(3840, 1440), native));
        assert!(resolution_is_allowed(Resolution::new(1920, 1080), native));
        assert!(!resolution_is_allowed(Resolution::new(2560, 1600), native));
    }

    #[test]
    fn disallowed_saved_gaming_profile_is_replaced_by_the_allowed_default() {
        let native = Some(Resolution::new(2560, 1440));
        let default = Resolution::new(1920, 1080);
        let mut profile = Some(Resolution::new(2560, 1600));

        replace_disallowed_profile(&mut profile, default, native);

        assert_eq!(profile, Some(default));
    }

    #[test]
    fn resolution_picker_labels_native_and_unavailable_modes() {
        let native = Resolution::new(5120, 1440);

        assert_eq!(
            resolution_picker_label(native, true, Some(native)),
            "5120 × 1440 (native)"
        );
        assert_eq!(
            resolution_picker_label(Resolution::new(3440, 1440), true, Some(native)),
            "3440 × 1440"
        );
        assert_eq!(
            resolution_picker_label(Resolution::new(2560, 1080), false, Some(native)),
            "2560 × 1080 (unavailable)"
        );
    }

    #[test]
    fn gaming_resolution_combo_uses_the_full_control_width() {
        let context = egui::Context::default();
        configure_context(&context);
        let resolutions = [Resolution::new(5120, 1440), Resolution::new(3440, 1440)];
        let mut selection = Some(resolutions[0]);
        let mut control_height = 0.0;

        let _output = context.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(440.0);
            let top = ui.cursor().top();
            gaming_resolution_combo_box(
                ui,
                "test-resolution-combo",
                &resolutions,
                &resolutions,
                Some(resolutions[0]),
                &mut selection,
            );
            control_height = ui.cursor().top() - top;
        });

        assert_eq!(control_height, 40.0);
    }

    #[test]
    fn resolution_tool_applies_only_a_real_change() {
        let current = display::Mode {
            resolution: Resolution::new(2560, 1080),
            refresh: 144,
        };
        let mut tool = ResolutionTool {
            current: Some(current),
            resolution: Some(current.resolution),
            ..ResolutionTool::default()
        };
        assert!(!tool.differs_from_current());

        tool.refresh = Some(144);
        assert!(!tool.differs_from_current());
        tool.refresh = Some(60);
        assert!(tool.differs_from_current());

        tool.refresh = None;
        tool.resolution = Some(Resolution::new(1920, 1080));
        assert!(tool.differs_from_current());

        tool.current = None;
        assert!(!tool.differs_from_current());
    }

    #[test]
    fn resolution_tool_tracks_each_display_and_resets_to_native() {
        let mode = |width, height, refresh| display::Mode {
            resolution: Resolution::new(width, height),
            refresh,
        };
        let held = area::ScreenArea {
            placement: area::Placement::Center,
            width: 1280,
            height: 720,
            ..area::ScreenArea::default()
        };
        let mut tool = ResolutionTool {
            monitor_id: Some("a".to_owned()),
            current: Some(mode(1920, 1080, 60)),
            resolution: Some(Resolution::new(1920, 1080)),
            ..ResolutionTool::default()
        };
        // Nothing drafted, nothing held: Apply has nothing to do.
        assert!(!tool.has_pending_change(tool.applied_area()));

        tool.area = held;
        assert!(tool.has_pending_change(tool.applied_area()));

        // Applied to "a", then another display is edited and "a" is returned to.
        tool.upsert(Touched {
            id: "a".to_owned(),
            device: r"\\.\DISPLAY1".to_owned(),
            original: mode(1920, 1080, 60),
            area: held,
        });
        assert!(tool.holds_covers());
        assert!(!tool.has_pending_change(tool.applied_area()));
        tool.monitor_id = Some("b".to_owned());
        tool.load_area();
        assert!(!tool.area.is_active());
        tool.monitor_id = Some("a".to_owned());
        tool.load_area();
        assert_eq!(tool.area, held);

        // Reset goes to native, and keeps the old refresh rate only for that same mode.
        let native = Some(Resolution::new(2560, 1440));
        assert_eq!(
            reset_target(mode(1280, 720, 144), native),
            (Resolution::new(2560, 1440), None)
        );
        assert_eq!(
            reset_target(mode(2560, 1440, 144), native),
            (Resolution::new(2560, 1440), Some(144))
        );
        assert_eq!(
            reset_target(mode(1280, 720, 60), None),
            (Resolution::new(1280, 720), Some(60))
        );
    }

    #[test]
    fn saving_keeps_driver_changes_and_still_resets_covers() {
        let mode = display::Mode {
            resolution: Resolution::new(1920, 1080),
            refresh: 60,
        };
        let cover = area::ScreenArea {
            placement: area::Placement::Top,
            width: 1280,
            height: 720,
            ..area::ScreenArea::default()
        };
        let touched = |id: &str, area| Touched {
            id: id.to_owned(),
            device: format!(r"\\.\{id}"),
            original: mode,
            area,
        };
        let mut tool = ResolutionTool::default();
        assert!(!tool.has_saveable());

        tool.upsert(touched("a", area::ScreenArea::default()));
        tool.upsert(touched("b", cover));
        assert!(tool.has_saveable());

        tool.save();
        // The driver change is permanent; the cover only lives while the app runs.
        assert_eq!(tool.saved, ["a"]);
        assert_eq!(tool.touched.len(), 1);
        assert_eq!(tool.touched[0].id, "b");
        assert!(tool.holds_covers());
        assert!(!tool.has_saveable());

        // A second change to the same monitor is saved without listing it twice.
        tool.upsert(touched("a", area::ScreenArea::default()));
        tool.save();
        assert_eq!(tool.saved, ["a"]);
    }

    #[test]
    fn tray_lists_each_saved_game_and_maps_clicks_back_to_it() {
        let profile = |exe: &str| GameProfile {
            exe: exe.to_owned(),
            ..GameProfile::default()
        };
        let profiles = [
            profile(r"C:\Games\Elden Ring\eldenring.exe"),
            profile(r"D:\Tom & Jerry.exe"),
            profile(""),
        ];
        // `&` would start a menu accelerator, so it is doubled.
        assert_eq!(
            tray_profile_labels(&profiles),
            ["eldenring", "Tom && Jerry", "Profile 3"]
        );

        assert_eq!(tray_profile_text("eldenring"), "Gaming Mode for eldenring");
        assert!(tray_profile_checked(1, Some(1)));
        assert!(!tray_profile_checked(0, Some(1)));
        assert!(!tray_profile_checked(0, None));
        assert_eq!(tray_profile_index("profile:0"), Some(0));
        assert_eq!(tray_profile_index("profile:12"), Some(12));
        assert_eq!(tray_profile_index(TRAY_NO_PROFILES_ID), None);
        assert_eq!(tray_profile_index("profile:x"), None);
        assert_eq!(tray_profile_index("quit"), None);
    }

    #[test]
    fn a_new_profile_starts_at_the_maximum_resolution_but_a_saved_one_is_kept() {
        let native = Resolution::new(3440, 1440);
        let mut fresh = None;
        initialize_profile(&mut fresh, native);
        assert_eq!(fresh, Some(native));

        let mut saved = Some(Resolution::new(1920, 1080));
        initialize_profile(&mut saved, native);
        assert_eq!(saved, Some(Resolution::new(1920, 1080)));
    }

    #[test]
    fn mode_transition_waits_for_the_button_click_animation() {
        let clicked_at = 10.0;
        let phase = bgd_logic::SwitchPhase::EnterPressed(clicked_at);

        assert_eq!(
            bgd_logic::switch_step(false, phase, 10.159, MODE_BUTTON_CLICK_ANIMATION_SECONDS),
            bgd_logic::SwitchStep::RepaintSoon
        );
        assert_eq!(
            bgd_logic::switch_step(false, phase, 10.160, MODE_BUTTON_CLICK_ANIMATION_SECONDS),
            bgd_logic::SwitchStep::ShowActivating(clicked_at)
        );
        assert_eq!(
            MODE_BUTTON_CLICK_ANIMATION_SECONDS,
            crate::sound::WARM_UP_MILLISECONDS as f64 / 1_000.0
        );
    }

    #[test]
    fn activation_without_resolution_preserves_every_other_configured_action() {
        let configured = FeatureChoices::default();

        let choices = activation_choices(&configured, false);

        assert!(!choices.change_resolution);
        assert_eq!(
            choices.change_output_device,
            configured.change_output_device
        );
        assert_eq!(choices.taskbar_auto_hide, configured.taskbar_auto_hide);
        assert_eq!(choices.desktop_icons, configured.desktop_icons);
        assert_eq!(choices.desktop_background, configured.desktop_background);
        assert_eq!(
            choices.minimize_all_windows,
            configured.minimize_all_windows
        );
    }

    #[test]
    fn unchecked_resolution_change_does_not_create_a_pending_transition() {
        let gaming = Resolution::new(3440, 1440);

        assert_eq!(pending_resolution_for_mode(true, false, Some(gaming)), None);
        assert_eq!(
            pending_resolution_for_mode(false, false, Some(gaming)),
            None
        );
    }

    #[test]
    fn checked_resolution_change_targets_the_requested_mode() {
        let gaming = Resolution::new(3440, 1440);
        let desktop = Resolution::new(5120, 1440);

        assert_eq!(
            pending_resolution_for_mode(true, true, Some(gaming)),
            Some(PendingResolution::gaming(gaming))
        );
        assert_eq!(
            pending_resolution_for_mode(false, true, Some(desktop)),
            Some(PendingResolution::desktop(desktop))
        );
    }

    #[test]
    fn app_counts_are_pluralized() {
        assert_eq!(app_count(1), "1 app");
        assert_eq!(app_count(3), "3 apps");
    }

    #[test]
    fn memory_note_reports_the_trim_in_gigabytes() {
        let report = |trimmed, before, after| boost::MemoryReport {
            trimmed,
            before,
            after,
        };
        const GB: u64 = 1_073_741_824;
        assert_eq!(
            memory_note(&report(0, GB, GB)),
            "No other programs to trim."
        );
        assert_eq!(
            memory_note(&report(41, 4 * GB, 6 * GB + GB / 2)),
            "Trimmed 41 processes. Memory ready for the game: 4.0 GB to 6.5 GB."
        );
    }

    #[test]
    fn quit_note_counts_forced_apps_and_lists_the_ones_that_survived() {
        let report = boost::QuitReport {
            closed: 2,
            forced: 1,
            left: vec!["Explorer".to_owned()],
        };
        assert_eq!(
            quit_note(&report),
            "Closed 3 apps, 1 by force. Could not close: Explorer."
        );
        let none = boost::QuitReport {
            closed: 0,
            forced: 0,
            left: Vec::new(),
        };
        assert_eq!(quit_note(&none), "No other apps to close.");
    }

    #[test]
    fn migrated_recovery_state_remains_available_when_its_rewrite_would_fail() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "borderless-gaming-mode-migration-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(MODE_STATE_FILE_NAME);
        let blocked_temporary_path = directory.join(MODE_STATE_TEMP_FILE_NAME);
        fs::write(
            &path,
            "(version:1,active:true,pending_resolution_target:Some((width:2560,height:1440)))",
        )
        .unwrap();
        fs::create_dir(&blocked_temporary_path).unwrap();

        let (state, needs_persist) = load_durable_mode_state_at(&path).unwrap().unwrap();

        assert!(needs_persist);
        assert!(state.active);
        assert_eq!(
            state.pending_resolution,
            Some(PendingResolution::gaming(Resolution::new(2560, 1440)))
        );
        assert!(save_durable_mode_state_at(&path, &blocked_temporary_path, &state).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn changing_gaming_resolution_preserves_a_desktop_retry() {
        let pending = PendingResolution::desktop(Resolution::new(5120, 1440));
        let mut saved = Some(pending);

        assert!(!cancel_pending_gaming_resolution(&mut saved));
        assert_eq!(saved, Some(pending));
    }

    #[test]
    fn changing_gaming_resolution_cancels_only_a_gaming_retry() {
        let mut saved = Some(PendingResolution::gaming(Resolution::new(3440, 1440)));

        assert!(cancel_pending_gaming_resolution(&mut saved));
        assert!(saved.is_none());
    }

    fn monitor(id: &str, primary: bool) -> display::Monitor {
        display::Monitor {
            id: id.to_owned(),
            device: format!(r"\\.\{id}"),
            label: id.to_owned(),
            primary,
            bounds: display::Bounds::default(),
        }
    }

    #[test]
    fn make_primary_only_runs_for_a_secondary_display_in_desktop_mode() {
        assert_eq!(primary_switch_blocker(true, false, false), None);
        assert!(primary_switch_blocker(false, false, false).is_some());
        assert!(primary_switch_blocker(true, true, false).is_some());
        assert!(primary_switch_blocker(true, false, true).is_some());
    }

    #[test]
    fn saved_monitor_falls_back_to_the_primary_one() {
        let monitors = [monitor("primary", true), monitor("side", false)];

        let chosen = |id| resolve_monitor(&monitors, id).map(|m| m.id.as_str());
        assert_eq!(chosen(Some("side")), Some("side"));
        assert_eq!(chosen(Some("unplugged")), Some("primary"));
        assert_eq!(chosen(None), Some("primary"));
        assert!(resolve_monitor(&[], Some("side")).is_none());
    }

    #[test]
    fn game_profiles_round_trip_through_storage() {
        let mut storage = MemoryStorage::default();
        let settings = Settings {
            profiles: vec![GameProfile {
                exe: r"C:\Games\Doom\doom.exe".to_owned(),
                monitor_id: Some("side".to_owned()),
                gaming_resolution: Some(Resolution::new(2560, 1440)),
                ..GameProfile::default()
            }],
            selected_profile: Some(0),
            gaming_monitor_id: Some("side".to_owned()),
            ..Settings::default()
        };

        store_settings(&mut storage, &settings);
        let restored: Settings = eframe::get_value(&storage, STORAGE_KEY).unwrap();

        assert_eq!(restored.selected_profile, Some(0));
        assert_eq!(restored.gaming_monitor_id.as_deref(), Some("side"));
        let profile = &restored.profiles[0];
        assert_eq!(profile.exe, r"C:\Games\Doom\doom.exe");
        assert_eq!(profile.monitor_id.as_deref(), Some("side"));
        assert_eq!(profile.gaming_resolution, Some(Resolution::new(2560, 1440)));
        assert_eq!(profile_label(profile, 0), "doom");
    }

    #[test]
    fn active_mode_and_taskbar_snapshot_round_trip_through_storage() {
        let mut storage = MemoryStorage::default();
        let settings = Settings {
            features: FeatureChoices {
                change_resolution: false,
                ..FeatureChoices::default()
            },
            gaming_mode_active: true,
            active_mode_features: Some(FeatureChoices::default()),
            taskbar_auto_hide_before_activation: Some(true),
            gaming_resolution: Some(Resolution::new(3440, 1440)),
            gaming_output_device_id: Some("gaming-speakers".to_owned()),
            output_before_activation: Some(OutputSnapshot {
                console: "desktop-console".to_owned(),
                multimedia: "desktop-media".to_owned(),
                communications: "desktop-comms".to_owned(),
            }),
            pending_resolution: Some(PendingResolution::gaming(Resolution::new(3440, 1440))),
            ..Settings::default()
        };

        store_settings(&mut storage, &settings);
        let restored: Settings = eframe::get_value(&storage, STORAGE_KEY).unwrap();

        assert!(restored.gaming_mode_active);
        assert!(!restored.features.change_resolution);
        assert_eq!(
            restored.gaming_resolution,
            Some(Resolution::new(3440, 1440))
        );
        assert_eq!(
            restored.gaming_output_device_id.as_deref(),
            Some("gaming-speakers")
        );
        assert_eq!(
            restored
                .output_before_activation
                .as_ref()
                .unwrap()
                .multimedia,
            "desktop-media"
        );
        assert!(restored.active_mode_features.is_some());
        assert_eq!(restored.taskbar_auto_hide_before_activation, Some(true));
        assert_eq!(
            restored.pending_resolution,
            Some(PendingResolution::gaming(Resolution::new(3440, 1440)))
        );
    }

    #[test]
    fn durable_mode_state_round_trips_through_an_atomic_file() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "borderless-gaming-mode-state-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(MODE_STATE_FILE_NAME);
        let temporary_path = directory.join(MODE_STATE_TEMP_FILE_NAME);
        let state = DurableModeState {
            active: true,
            active_mode_features: Some(FeatureChoices::default()),
            taskbar_auto_hide_before_activation: Some(false),
            output_before_activation: Some(OutputSnapshot {
                console: "desktop-console".to_owned(),
                multimedia: "desktop-media".to_owned(),
                communications: "desktop-comms".to_owned(),
            }),
            pending_resolution: Some(PendingResolution::gaming(Resolution::new(2560, 1440))),
            ..DurableModeState::default()
        };

        save_durable_mode_state_at(&path, &temporary_path, &state).unwrap();
        let restored: DurableModeState =
            ron::from_str(&fs::read_to_string(&path).unwrap()).unwrap();

        assert!(restored.active);
        assert!(restored.active_mode_features.is_some());
        assert_eq!(restored.taskbar_auto_hide_before_activation, Some(false));
        assert_eq!(
            restored.output_before_activation.as_ref().unwrap().console,
            "desktop-console"
        );
        assert_eq!(
            restored.pending_resolution,
            Some(PendingResolution::gaming(Resolution::new(2560, 1440)))
        );

        save_durable_mode_state_at(&path, &temporary_path, &DurableModeState::default()).unwrap();
        let restored: DurableModeState =
            ron::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(!restored.active);
        assert!(restored.active_mode_features.is_none());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn transparency_slider_uses_the_full_available_width() {
        let context = egui::Context::default();
        configure_context(&context);
        let mut transparency = 40;
        let mut available_width = 0.0;
        let mut slider_size = Vec2::ZERO;

        let _output = context.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(440.0);
            available_width = ui.available_width();
            slider_size = window_transparency_slider(ui, &mut transparency)
                .rect
                .size();
        });

        assert!((slider_size.x - available_width).abs() <= 0.5);
        assert_eq!(slider_size.y, TRANSPARENCY_CONTROL_HEIGHT - 28.0);
    }

    #[test]
    fn tray_mode_menu_tracks_the_current_transition() {
        assert_eq!(
            tray_mode_menu_presentation(ModeVisualState::Desktop),
            ("Activate Gaming Mode".to_owned(), true)
        );
        assert_eq!(
            tray_mode_menu_presentation(ModeVisualState::EnterPressed),
            ("Activate Gaming Mode".to_owned(), false)
        );
        assert_eq!(
            tray_mode_menu_presentation(ModeVisualState::Activating),
            ("Activating…".to_owned(), false)
        );
        assert_eq!(
            tray_mode_menu_presentation(ModeVisualState::Gaming),
            ("Restore Desktop Mode".to_owned(), true)
        );
        assert_eq!(
            tray_mode_menu_presentation(ModeVisualState::RestorePressed),
            ("Restore Desktop Mode".to_owned(), false)
        );
        assert_eq!(
            tray_mode_menu_presentation(ModeVisualState::Restoring),
            ("Restoring…".to_owned(), false)
        );
    }

    #[test]
    fn tray_tooltip_names_the_mode_and_the_restore_hotkey_only_when_held() {
        assert_eq!(
            tray_tooltip(ModeVisualState::Desktop, None),
            "Borderless Gaming Desktop: Desktop Mode"
        );
        // Only held in Desktop Mode when the user opted in to starting with it.
        assert_eq!(
            tray_tooltip(ModeVisualState::Desktop, Some("Ctrl+Alt+G")),
            "Borderless Gaming Desktop: Desktop Mode (Ctrl+Alt+G starts Gaming Mode)"
        );
        assert_eq!(
            tray_tooltip(ModeVisualState::Gaming, Some("Ctrl+Alt+G")),
            "Borderless Gaming Desktop: Gaming Mode (Ctrl+Alt+G restores the desktop)"
        );
        assert_eq!(
            tray_tooltip(ModeVisualState::Gaming, None),
            "Borderless Gaming Desktop: Gaming Mode"
        );
        assert!(
            tray_tooltip(ModeVisualState::Restoring, Some("Ctrl+Alt+G"))
                .ends_with("restoring Desktop Mode…")
        );
        // Windows cuts notification-area tooltips at 127 characters.
        for state in [
            ModeVisualState::Desktop,
            ModeVisualState::EnterPressed,
            ModeVisualState::Activating,
            ModeVisualState::Gaming,
            ModeVisualState::RestorePressed,
            ModeVisualState::Restoring,
        ] {
            assert!(
                tray_tooltip(state, Some("Ctrl+Alt+Shift+F12"))
                    .encode_utf16()
                    .count()
                    < 128
            );
        }
    }

    #[test]
    fn tray_default_action_opens_the_window() {
        assert_eq!(TRAY_OPEN_MENU_POSITION, 0);
        assert_eq!(tray_default_command(), TrayCommand::Open);
    }

    #[test]
    fn taskbar_button_says_what_the_next_press_does() {
        assert_eq!(taskbar_access_label(false), "Show taskbar");
        assert_eq!(taskbar_access_label(true), "Hide taskbar again");
    }

    #[test]
    fn mode_button_tracks_click_and_apply_phases() {
        assert_eq!(
            mode_button_presentation(ModeVisualState::EnterPressed),
            ("Activate gaming mode".to_owned(), false)
        );
        assert!(!mode_button_enabled(ModeVisualState::EnterPressed));
        assert_eq!(
            mode_button_presentation(ModeVisualState::Activating),
            ("Activating...".to_owned(), true)
        );
        assert!(!mode_button_enabled(ModeVisualState::Activating));
        assert_eq!(
            mode_button_presentation(ModeVisualState::RestorePressed),
            ("Restore desktop mode".to_owned(), false)
        );
        assert!(!mode_button_enabled(ModeVisualState::RestorePressed));
        assert_eq!(
            mode_button_presentation(ModeVisualState::Restoring),
            ("Restoring...".to_owned(), false)
        );
        assert!(!mode_button_enabled(ModeVisualState::Restoring));
    }

    #[test]
    fn activating_tray_led_blinks_twice_per_second() {
        assert_eq!(
            activating_tray_icon_state(0.0),
            TrayIconState::ActivatingBright
        );
        assert_eq!(
            activating_tray_icon_state(0.499),
            TrayIconState::ActivatingBright
        );
        assert_eq!(
            activating_tray_icon_state(0.5),
            TrayIconState::ActivatingDim
        );
        assert_eq!(
            activating_tray_icon_state(0.999),
            TrayIconState::ActivatingDim
        );
        assert_eq!(
            activating_tray_icon_state(1.0),
            TrayIconState::ActivatingBright
        );
    }

    #[test]
    fn late_viewport_hook_overrides_corrupt_saved_geometry() {
        let viewport = egui::ViewportBuilder::default()
            .with_inner_size([160.0, 64.0])
            .with_min_inner_size([64.0, 64.0])
            .with_max_inner_size([160.0, 64.0])
            .with_clamp_size_to_monitor_size(true)
            .with_fullscreen(true)
            .with_maximized(true)
            .with_decorations(true)
            .with_resizable(true)
            .with_maximize_button(true);

        let fixed = fixed_viewport(viewport);
        let size = Some(Vec2::from(WINDOW_SIZE));

        assert_eq!(fixed.inner_size, size);
        assert_eq!(fixed.min_inner_size, size);
        assert_eq!(fixed.max_inner_size, size);
        assert_eq!(fixed.clamp_size_to_monitor_size, Some(false));
        assert_eq!(fixed.fullscreen, Some(false));
        assert_eq!(fixed.maximized, Some(false));
        assert_eq!(fixed.decorations, Some(false));
        assert_eq!(fixed.resizable, Some(false));
        assert_eq!(fixed.maximize_button, Some(false));
    }

    #[test]
    fn tray_hidden_window_is_invisible_and_not_minimized() {
        let context = egui::Context::default();

        let output = context.run_ui(egui::RawInput::default(), |ui| {
            hide_to_tray(ui.ctx());
        });
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;

        assert_eq!(
            commands,
            &[
                egui::ViewportCommand::Visible(false),
                egui::ViewportCommand::Minimized(false),
            ]
        );
    }

    #[test]
    fn iconic_window_size_is_never_accepted_as_fixed() {
        assert!(is_fixed_window_size(Vec2::from(WINDOW_SIZE)));
        assert!(!is_fixed_window_size(Vec2::new(160.0, 64.0)));
    }

    #[test]
    fn fixed_window_width_holds_two_columns_between_the_side_margins() {
        assert_eq!(WINDOW_SIZE, [938.0, 820.0]);
        // 24 side margins and the 10 default gap leave two columns of 440.
        assert_eq!((WINDOW_WIDTH - 2.0 * 24.0 - 10.0) / 2.0, 440.0);
    }

    #[test]
    fn final_card_border_fits_inside_scroll_clip() {
        // Lays out the collapsed application-behavior card after `spacer` pixels
        // and returns the card rect with the bottom of its scroll clip.
        fn final_card(spacer: f32) -> (egui::Rect, f32) {
            let context = egui::Context::default();
            configure_context(&context);
            let output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::from(WINDOW_SIZE),
                    )),
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default()
                        .frame(Frame::new().inner_margin(Margin {
                            left: 24,
                            right: 24,
                            top: 32,
                            bottom: MAIN_BOTTOM_INSET,
                        }))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .auto_shrink([false, false])
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .show(ui, |ui| {
                                    ui.allocate_exact_size(
                                        Vec2::new(1.0, spacer),
                                        egui::Sense::hover(),
                                    );
                                    card(ui, |ui| {
                                        egui::CollapsingHeader::new(
                                            RichText::new("Application behavior")
                                                .size(15.0)
                                                .strong(),
                                        )
                                        .default_open(false)
                                        .show(ui, |_| {});
                                    });
                                });
                        });
                },
            );
            let card_shape = output
                .shapes
                .iter()
                .find(|shape| {
                    matches!(
                        &shape.shape, egui::epaint::Shape::Rect(rect) if rect.fill == CARD
                    )
                })
                .expect("application behavior card was painted");
            let egui::epaint::Shape::Rect(rect) = &card_shape.shape else {
                unreachable!("matched a rect above");
            };
            (rect.rect, card_shape.clip_rect.bottom())
        }

        // A column that runs exactly as tall as the window allows: the 32 top
        // margin, then content, the bottom inset and a pixel for the border.
        // The probe run, with no spacer, shows the item spacing before the card.
        let top_margin = 32.0;
        let fitting_content_height =
            WINDOW_HEIGHT - top_margin - f32::from(MAIN_BOTTOM_INSET) - 1.0;
        let (probe, _) = final_card(0.0);
        let gap = probe.top() - top_margin;
        let (card_rect, clip_bottom) = final_card(fitting_content_height - probe.height() - gap);

        assert!(
            card_rect.bottom() + 1.0 <= clip_bottom,
            "card bottom {} is clipped at {clip_bottom}",
            card_rect.bottom()
        );
    }

    #[test]
    fn another_styled_checkbox_row_uses_thirty_six_pixels() {
        fn rows_height(row_count: usize) -> f32 {
            let context = egui::Context::default();
            configure_context(&context);
            let mut height = 0.0;

            let _output = context.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(440.0);
                let top = ui.cursor().top();
                card(ui, |ui| {
                    let mut checked = true;
                    for index in 0..row_count {
                        accent_checkbox(ui, &mut checked, &format!("Option {index}"));
                    }
                });
                height = ui.cursor().top() - top;
            });

            height
        }

        assert_eq!(rows_height(4) - rows_height(3), 36.0);
    }

    #[test]
    fn app_bundles_only_the_proportional_typeface_it_uses() {
        let fonts = app_fonts();

        assert_eq!(fonts.font_data.len(), 1);
        assert!(fonts.font_data.contains_key("Ubuntu-Light"));
        assert_eq!(fonts.families[&FontFamily::Proportional], ["Ubuntu-Light"]);
    }

    #[test]
    fn context_initialization_keeps_the_custom_font_installed() {
        let context = egui::Context::default();
        configure_context(&context);
        let mut label_size = Vec2::ZERO;

        let _output = context.run_ui(egui::RawInput::default(), |ui| {
            label_size = ui.label("Gaming mode actions").rect.size();
        });

        assert!(label_size.x > 50.0);
        assert!(label_size.y > 10.0);
    }
}

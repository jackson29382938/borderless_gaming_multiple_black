use std::{cmp::Reverse, collections::BTreeSet, fmt, mem::size_of};

use serde::{Deserialize, Serialize};
use windows::{
    Win32::{
        Devices::Display::{
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE, DISPLAYCONFIG_DEVICE_INFO_HEADER,
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
            DISPLAYCONFIG_ROTATION_ROTATE90, DISPLAYCONFIG_ROTATION_ROTATE270,
            DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_PREFERRED_MODE,
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
            QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE,
            SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE, SetDisplayConfig,
        },
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_FOUND, ERROR_SUCCESS, HWND, POINTL},
        Graphics::Gdi::{
            CDS_NORESET, CDS_SET_PRIMARY, CDS_TEST, CDS_TYPE, CDS_UPDATEREGISTRY,
            ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE, DISP_CHANGE_BADDUALVIEW,
            DISP_CHANGE_BADFLAGS, DISP_CHANGE_BADMODE, DISP_CHANGE_BADPARAM, DISP_CHANGE_FAILED,
            DISP_CHANGE_NOTUPDATED, DISP_CHANGE_RESTART, DISP_CHANGE_SUCCESSFUL,
            DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW,
            DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS,
            ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW, EnumDisplaySettingsW, GetMonitorInfoW,
            MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW, MonitorFromWindow,
        },
    },
    core::PCWSTR,
};

/// `EnumDisplayDevicesW` flag that returns the monitor's stable interface path
/// in `DeviceID`.
const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 1;

/// A display resolution in physical pixels.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

impl Resolution {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

impl fmt::Display for Resolution {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} × {}", self.width, self.height)
    }
}

/// A resolution together with its refresh rate in hertz.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Mode {
    pub resolution: Resolution,
    pub refresh: u32,
}

impl fmt::Display for Mode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.resolution)?;
        // 0 and 1 mean "hardware default" to the driver, not a real rate.
        if self.refresh > 1 {
            write!(formatter, " @ {} Hz", self.refresh)?;
        }
        Ok(())
    }
}

/// The result of asking Windows to apply a supported resolution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeOutcome {
    Applied,
    RestartRequired,
}

/// A failure reported by `ChangeDisplaySettingsExW`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeError {
    BadDualView,
    BadFlags,
    BadMode,
    BadParameter,
    Failed,
    NotUpdated,
    Unknown(i32),
}

impl fmt::Display for ChangeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::BadDualView => "the display driver does not support this change in DualView mode",
            Self::BadFlags => "an invalid set of display-change flags was supplied",
            Self::BadMode => "the requested display mode is not supported",
            Self::BadParameter => "an invalid display parameter was supplied",
            Self::Failed => "the display driver rejected the change",
            Self::NotUpdated => "Windows did not update the display mode",
            Self::Unknown(code) => {
                return write!(formatter, "unknown display-change result ({code})");
            }
        };

        formatter.write_str(message)
    }
}

impl std::error::Error for ChangeError {}

/// An error encountered while reading or changing a display mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DisplayError {
    NoResolutions,
    CurrentResolutionUnavailable,
    NativeResolutionUnavailable,
    DisplayConfigurationFailed(u32),
    ValidationFailed(ChangeError),
    ApplyFailed(ChangeError),
    PrimaryChangeFailed(ChangeError),
    LayoutRejected(i32),
}

impl fmt::Display for DisplayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoResolutions => formatter.write_str("Windows reported no display modes"),
            Self::CurrentResolutionUnavailable => {
                formatter.write_str("Windows could not read the display's current mode")
            }
            Self::NativeResolutionUnavailable => {
                formatter.write_str("Windows could not identify the display's preferred mode")
            }
            Self::DisplayConfigurationFailed(code) => {
                write!(
                    formatter,
                    "Windows display configuration query failed ({code})"
                )
            }
            Self::ValidationFailed(error) => {
                write!(
                    formatter,
                    "the requested resolution failed validation: {error}"
                )
            }
            Self::ApplyFailed(error) => {
                write!(
                    formatter,
                    "Windows could not apply the requested resolution: {error}"
                )
            }
            Self::PrimaryChangeFailed(error) => {
                write!(
                    formatter,
                    "Windows could not change the primary display: {error}"
                )
            }
            Self::LayoutRejected(code) => {
                write!(
                    formatter,
                    "Windows rejected the new display layout (code {code})"
                )
            }
        }
    }
}

impl std::error::Error for DisplayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ValidationFailed(error)
            | Self::ApplyFailed(error)
            | Self::PrimaryChangeFailed(error) => Some(error),
            Self::NoResolutions
            | Self::CurrentResolutionUnavailable
            | Self::NativeResolutionUnavailable
            | Self::DisplayConfigurationFailed(_)
            | Self::LayoutRejected(_) => None,
        }
    }
}

/// A monitor's rectangle on the virtual desktop, in physical pixels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// A monitor that is currently part of the desktop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Monitor {
    /// Stable device-interface path. Unlike `device`, it survives reboots and
    /// `\\.\DISPLAYn` renumbering, so profiles save this.
    pub id: String,
    /// Current GDI name, the handle every display API below takes.
    pub device: String,
    pub label: String,
    pub primary: bool,
    pub bounds: Bounds,
}

/// Lists the monitors attached to the desktop, primary first.
///
/// An empty list means enumeration failed; callers then fall back to the
/// primary display (`device: None`).
pub fn monitors() -> Vec<Monitor> {
    let mut monitors = Vec::new();

    for index in 0_u32.. {
        let mut adapter = initialized_device();
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut adapter, 0) }.as_bool() {
            break;
        }
        if adapter.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 == 0 {
            continue;
        }
        let Ok(mode) = current_mode(&adapter.DeviceName) else {
            continue;
        };

        let device = from_wide(&adapter.DeviceName);
        let mut monitor = initialized_device();
        let found = unsafe {
            EnumDisplayDevicesW(
                PCWSTR(adapter.DeviceName.as_ptr()),
                0,
                &mut monitor,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        }
        .as_bool();
        let primary = adapter.StateFlags.0 & DISPLAY_DEVICE_PRIMARY_DEVICE.0 != 0;
        let resolution = Resolution::new(mode.dmPelsWidth, mode.dmPelsHeight);
        let position = unsafe { mode.Anonymous1.Anonymous2.dmPosition };

        monitors.push(Monitor {
            id: if found {
                from_wide(&monitor.DeviceID)
            } else {
                device.clone()
            },
            label: monitor_label(&device, resolution, primary),
            device,
            primary,
            bounds: Bounds {
                x: position.x,
                y: position.y,
                width: resolution.width,
                height: resolution.height,
            },
        });
    }

    monitors.sort_by_key(|monitor| !monitor.primary);
    monitors
}

fn monitor_label(device: &str, resolution: Resolution, primary: bool) -> String {
    // `\\.\DISPLAY2` -> "2", the number Windows Settings shows for the monitor.
    let number = device.rsplit("DISPLAY").next().unwrap_or(device);
    let suffix = if primary { " · Primary" } else { "" };
    format!("Display {number} · {resolution}{suffix}")
}

/// Returns the unique resolutions supported by a display (`None` = primary).
///
/// Resolutions are ordered by height first, then width, both largest to
/// smallest. Refresh-rate and color-depth variants are intentionally collapsed
/// for a compact picker.
pub fn resolutions(device: Option<&str>) -> Result<Vec<Resolution>, DisplayError> {
    let device = wide(device);
    let mut resolutions = Vec::new();
    let mut mode_number = 0_u32;

    loop {
        let mut mode = initialized_mode();

        // A null device name makes EnumDisplaySettingsW use the primary display.
        let found = unsafe {
            EnumDisplaySettingsW(
                pcwstr(&device),
                ENUM_DISPLAY_SETTINGS_MODE(mode_number),
                &mut mode,
            )
        }
        .as_bool();

        if !found {
            break;
        }

        resolutions.push(Resolution::new(mode.dmPelsWidth, mode.dmPelsHeight));

        let Some(next_mode_number) = mode_number.checked_add(1) else {
            break;
        };
        mode_number = next_mode_number;
    }

    let resolutions = deduplicate_resolutions(resolutions);
    if resolutions.is_empty() {
        Err(DisplayError::NoResolutions)
    } else {
        Ok(resolutions)
    }
}

/// Returns the current resolution of a display (`None` = primary).
pub fn resolution(device: Option<&str>) -> Result<Resolution, DisplayError> {
    let mode = current_mode(&wide(device))?;
    Ok(Resolution::new(mode.dmPelsWidth, mode.dmPelsHeight))
}

/// Returns the live resolution and refresh rate of a display (`None` = primary).
pub fn current(device: Option<&str>) -> Result<Mode, DisplayError> {
    let mode = current_mode(&wide(device))?;
    Ok(Mode {
        resolution: Resolution::new(mode.dmPelsWidth, mode.dmPelsHeight),
        refresh: mode.dmDisplayFrequency,
    })
}

/// Returns the refresh rates a display offers at `resolution`, highest first.
pub fn refresh_rates(device: Option<&str>, resolution: Resolution) -> Vec<u32> {
    let device = wide(device);
    let mut rates = Vec::new();

    for mode_number in 0.. {
        let mut mode = initialized_mode();
        let found = unsafe {
            EnumDisplaySettingsW(
                pcwstr(&device),
                ENUM_DISPLAY_SETTINGS_MODE(mode_number),
                &mut mode,
            )
        }
        .as_bool();
        if !found {
            break;
        }
        if (mode.dmPelsWidth, mode.dmPelsHeight) == (resolution.width, resolution.height) {
            rates.push(mode.dmDisplayFrequency);
        }
    }

    unique_refresh_rates(rates)
}

fn unique_refresh_rates(rates: impl IntoIterator<Item = u32>) -> Vec<u32> {
    let mut rates = rates
        .into_iter()
        .filter(|&rate| rate > 1)
        .collect::<Vec<_>>();
    rates.sort_unstable_by_key(|&rate| Reverse(rate));
    rates.dedup();
    rates
}

/// Returns the preferred (native) resolution of a monitor (`None` = primary).
pub fn native_resolution(device: Option<&str>) -> Result<Resolution, DisplayError> {
    let name = match device {
        Some(device) => device.to_owned(),
        None => from_wide(&primary_gdi_device_name()?),
    };
    let (paths, _) = active_display_configuration()?;
    let path = paths.iter().find(|path| {
        source_gdi_device_name(path)
            .is_some_and(|source| from_wide(&source).eq_ignore_ascii_case(&name))
    });

    let Some(path) = path else {
        return Err(DisplayError::NativeResolutionUnavailable);
    };

    let mut preferred = DISPLAYCONFIG_TARGET_PREFERRED_MODE {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE,
            size: size_of::<DISPLAYCONFIG_TARGET_PREFERRED_MODE>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };

    let result = unsafe { DisplayConfigGetDeviceInfo(&mut preferred.header) };
    if result != ERROR_SUCCESS.0 as i32 || preferred.width == 0 || preferred.height == 0 {
        return Err(DisplayError::NativeResolutionUnavailable);
    }

    let rotated = path.targetInfo.rotation == DISPLAYCONFIG_ROTATION_ROTATE90
        || path.targetInfo.rotation == DISPLAYCONFIG_ROTATION_ROTATE270;
    let (width, height) = if rotated {
        (preferred.height, preferred.width)
    } else {
        (preferred.width, preferred.height)
    };

    Ok(Resolution::new(width, height))
}

/// Tests and then dynamically applies a resolution to a display (`None` = primary).
///
/// Only width and height are requested, plus `refresh` hertz when it is a real
/// rate, so Windows can retain or choose compatible values for color depth,
/// orientation, and the remaining mode fields.
pub fn set_mode(
    device: Option<&str>,
    resolution: Resolution,
    refresh: Option<u32>,
) -> Result<ChangeOutcome, DisplayError> {
    let device = wide(device);
    let mode = validated_mode(&device, resolution, refresh)?;

    // Apply dynamically without making the Gaming profile Windows' default.
    let result =
        unsafe { ChangeDisplaySettingsExW(pcwstr(&device), Some(&mode), None, CDS_TYPE(0), None) };
    map_change_result(result).map_err(DisplayError::ApplyFailed)
}

pub(crate) fn gaming_refresh(
    device: Option<&str>,
    target: Resolution,
    current: u32,
) -> Result<Option<u32>, DisplayError> {
    let rates = refresh_rates(device, target);
    let wide = wide(device);
    if rates.is_empty() {
        return Ok(None);
    }
    let mut choices = rates
        .contains(&current)
        .then_some(current)
        .into_iter()
        .chain(rates.into_iter().filter(|&rate| rate != current));
    let first = choices
        .next()
        .expect("at least one advertised refresh rate");
    let error = match validated_mode(&wide, target, Some(first)) {
        Ok(_) => return Ok(Some(first)),
        Err(error) => error,
    };
    choices
        .find(|&rate| validated_mode(&wide, target, Some(rate)).is_ok())
        .map(Some)
        .ok_or(error)
}

fn validated_mode(
    device: &[u16],
    resolution: Resolution,
    refresh: Option<u32>,
) -> Result<DEVMODEW, DisplayError> {
    let mut mode = current_mode(device)?;
    mode.dmPelsWidth = resolution.width;
    mode.dmPelsHeight = resolution.height;
    mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
    if let Some(refresh) = refresh.filter(|&refresh| refresh > 1) {
        mode.dmDisplayFrequency = refresh;
        mode.dmFields |= DM_DISPLAYFREQUENCY;
    }

    // The first call is non-mutating and asks the driver to validate the mode.
    let validation =
        unsafe { ChangeDisplaySettingsExW(pcwstr(device), Some(&mode), None, CDS_TEST, None) };
    map_change_result(validation).map_err(DisplayError::ValidationFailed)?;

    Ok(mode)
}

/// Makes the monitor with this stable `id` the primary display.
///
/// Windows pins the primary display at (0,0), so every monitor is moved by the
/// same offset and the physical layout stays intact. A monitor that is gone or
/// already primary is a no-op.
///
/// Tries the display-config (CCD) API first, the same one the Settings app uses,
/// because some drivers reject the legacy per-monitor `ChangeDisplaySettingsExW`
/// path with `DISP_CHANGE_FAILED`. The legacy path stays as a fallback.
pub fn set_primary(id: &str) -> Result<(), DisplayError> {
    let monitors = monitors();
    let Some(target) = monitors
        .iter()
        .find(|monitor| monitor.id == id && !monitor.primary)
    else {
        return Ok(());
    };

    let ccd = set_primary_ccd(&target.device);
    if ccd.is_ok() && is_primary(id) {
        return Ok(());
    }

    set_primary_legacy(&monitors, target).map_err(|legacy| ccd.err().unwrap_or(legacy))
}

fn is_primary(id: &str) -> bool {
    monitors()
        .iter()
        .any(|monitor| monitor.id == id && monitor.primary)
}

/// Shifts the whole active desktop so the `device` source sits at (0,0).
fn set_primary_ccd(device: &str) -> Result<(), DisplayError> {
    let (paths, mut modes) = active_display_configuration()?;
    let origin = paths
        .iter()
        .find(|path| {
            source_gdi_device_name(path)
                .is_some_and(|name| from_wide(&name).eq_ignore_ascii_case(device))
        })
        .and_then(|path| source_position(path, &modes))
        .ok_or(DisplayError::LayoutRejected(ERROR_NOT_FOUND.0 as i32))?;
    shift_sources(&mut modes, origin);

    // Validate first so an unsupported layout never half-applies.
    let flags = SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
    let result = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), SDC_VALIDATE | flags) };
    if result != ERROR_SUCCESS.0 as i32 {
        return Err(DisplayError::LayoutRejected(result));
    }

    let result = unsafe {
        SetDisplayConfig(
            Some(&paths),
            Some(&modes),
            SDC_APPLY | SDC_SAVE_TO_DATABASE | flags,
        )
    };
    if result != ERROR_SUCCESS.0 as i32 {
        return Err(DisplayError::LayoutRejected(result));
    }
    Ok(())
}

fn source_position(
    path: &DISPLAYCONFIG_PATH_INFO,
    modes: &[DISPLAYCONFIG_MODE_INFO],
) -> Option<POINTL> {
    let mode = modes.get(unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize)?;
    // Only a source entry has a valid `sourceMode`; don't read the union otherwise.
    if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
        return None;
    }
    Some(unsafe { mode.Anonymous.sourceMode.position })
}

/// Moves every source so `origin` becomes (0,0), keeping their relative layout.
fn shift_sources(modes: &mut [DISPLAYCONFIG_MODE_INFO], origin: POINTL) {
    for mode in modes
        .iter_mut()
        .filter(|mode| mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
    {
        let position = unsafe { &mut mode.Anonymous.sourceMode.position };
        position.x -= origin.x;
        position.y -= origin.y;
    }
}

// ponytail: no rollback if a middle step fails; the queued registry updates stay
// until the next successful change. Revisit if drivers reject this in practice.
fn set_primary_legacy(monitors: &[Monitor], target: &Monitor) -> Result<(), DisplayError> {
    for monitor in monitors {
        let device = wide(Some(&monitor.device));
        let mut mode = current_mode(&device)?;
        mode.dmFields |= DM_POSITION;
        mode.Anonymous1.Anonymous2.dmPosition = shifted(monitor.bounds, target.bounds);

        // NORESET queues each change; the final call below applies them together.
        let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
        if monitor.id == target.id {
            flags |= CDS_SET_PRIMARY;
        }
        let result =
            unsafe { ChangeDisplaySettingsExW(pcwstr(&device), Some(&mode), None, flags, None) };
        map_change_result(result).map_err(DisplayError::PrimaryChangeFailed)?;
    }

    let result = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    map_change_result(result)
        .map(drop)
        .map_err(DisplayError::PrimaryChangeFailed)
}

/// Where `bounds` lands once `origin` becomes the desktop's (0,0).
fn shifted(bounds: Bounds, origin: Bounds) -> POINTL {
    POINTL {
        x: bounds.x - origin.x,
        y: bounds.y - origin.y,
    }
}

fn initialized_mode() -> DEVMODEW {
    DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    }
}

fn initialized_device() -> DISPLAY_DEVICEW {
    DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    }
}

/// Encodes a GDI device name; empty means the primary display.
fn wide(device: Option<&str>) -> Vec<u16> {
    device.map_or_else(Vec::new, |device| {
        device.encode_utf16().chain([0]).collect()
    })
}

fn pcwstr(device: &[u16]) -> PCWSTR {
    if device.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(device.as_ptr())
    }
}

fn from_wide(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

fn current_mode(device: &[u16]) -> Result<DEVMODEW, DisplayError> {
    let mut mode = initialized_mode();

    // ENUM_CURRENT_SETTINGS reads the live mode; a null name is the primary display.
    let found =
        unsafe { EnumDisplaySettingsW(pcwstr(device), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool();

    found
        .then_some(mode)
        .ok_or(DisplayError::CurrentResolutionUnavailable)
}

fn primary_gdi_device_name() -> Result<[u16; 32], DisplayError> {
    let monitor = unsafe { MonitorFromWindow(HWND::default(), MONITOR_DEFAULTTOPRIMARY) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

    let found = unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool();
    found
        .then_some(info.szDevice)
        .ok_or(DisplayError::NativeResolutionUnavailable)
}

fn source_gdi_device_name(path: &DISPLAYCONFIG_PATH_INFO) -> Option<[u16; 32]> {
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };

    let result = unsafe { DisplayConfigGetDeviceInfo(&mut source.header) };
    (result == ERROR_SUCCESS.0 as i32).then_some(source.viewGdiDeviceName)
}

fn active_display_configuration()
-> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), DisplayError> {
    for _ in 0..4 {
        let mut path_count = 0_u32;
        let mut mode_count = 0_u32;
        let result = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
        };
        if result != ERROR_SUCCESS {
            return Err(DisplayError::DisplayConfigurationFailed(result.0));
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let result = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };

        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != ERROR_SUCCESS {
            return Err(DisplayError::DisplayConfigurationFailed(result.0));
        }

        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        return Ok((paths, modes));
    }

    Err(DisplayError::NativeResolutionUnavailable)
}

fn deduplicate_resolutions(resolutions: impl IntoIterator<Item = Resolution>) -> Vec<Resolution> {
    let mut resolutions = resolutions
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    sort_resolutions_descending(&mut resolutions);
    resolutions
}

pub(crate) fn sort_resolutions_descending(resolutions: &mut [Resolution]) {
    resolutions.sort_unstable_by_key(|resolution| Reverse((resolution.height, resolution.width)));
}

fn map_change_result(result: DISP_CHANGE) -> Result<ChangeOutcome, ChangeError> {
    match result {
        DISP_CHANGE_SUCCESSFUL => Ok(ChangeOutcome::Applied),
        DISP_CHANGE_RESTART => Ok(ChangeOutcome::RestartRequired),
        DISP_CHANGE_BADDUALVIEW => Err(ChangeError::BadDualView),
        DISP_CHANGE_BADFLAGS => Err(ChangeError::BadFlags),
        DISP_CHANGE_BADMODE => Err(ChangeError::BadMode),
        DISP_CHANGE_BADPARAM => Err(ChangeError::BadParameter),
        DISP_CHANGE_FAILED => Err(ChangeError::Failed),
        DISP_CHANGE_NOTUPDATED => Err(ChangeError::NotUpdated),
        other => Err(ChangeError::Unknown(other.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolutions_are_deduplicated_and_sorted_by_height_then_width_descending() {
        let resolutions = deduplicate_resolutions([
            Resolution::new(3840, 1080),
            Resolution::new(1280, 720),
            Resolution::new(2560, 1440),
            Resolution::new(3440, 1440),
            Resolution::new(3840, 1080),
            Resolution::new(1920, 1200),
        ]);

        assert_eq!(
            resolutions,
            [
                Resolution::new(3440, 1440),
                Resolution::new(2560, 1440),
                Resolution::new(1920, 1200),
                Resolution::new(3840, 1080),
                Resolution::new(1280, 720),
            ]
        );
    }

    #[test]
    fn resolution_has_a_picker_friendly_label() {
        assert_eq!(Resolution::new(2560, 1440).to_string(), "2560 × 1440");
    }

    #[test]
    fn mode_label_shows_a_real_refresh_rate_only() {
        let resolution = Resolution::new(2560, 1080);
        assert_eq!(
            Mode {
                resolution,
                refresh: 144
            }
            .to_string(),
            "2560 × 1080 @ 144 Hz"
        );
        assert_eq!(
            Mode {
                resolution,
                refresh: 1
            }
            .to_string(),
            "2560 × 1080"
        );
    }

    #[test]
    fn refresh_rates_are_unique_real_and_highest_first() {
        assert_eq!(
            unique_refresh_rates([60, 144, 0, 60, 1, 120, 144]),
            [144, 120, 60]
        );
        assert!(unique_refresh_rates([0, 1]).is_empty());
    }

    #[test]
    fn monitor_labels_use_the_windows_display_number() {
        let resolution = Resolution::new(2560, 1440);
        assert_eq!(
            monitor_label(r"\\.\DISPLAY2", resolution, false),
            "Display 2 · 2560 × 1440"
        );
        assert_eq!(
            monitor_label(r"\\.\DISPLAY1", resolution, true),
            "Display 1 · 2560 × 1440 · Primary"
        );
        assert_eq!(from_wide(&wide(Some("abc"))), "abc");
    }

    #[test]
    fn a_new_primary_moves_every_monitor_by_the_same_offset() {
        let small = Bounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let big = Bounds {
            x: 1920,
            y: -200,
            width: 3440,
            height: 1440,
        };

        let to_big = shifted(big, big);
        assert_eq!((to_big.x, to_big.y), (0, 0));
        let to_small = shifted(small, big);
        assert_eq!((to_small.x, to_small.y), (-1920, 200));
        let back = shifted(big, small);
        assert_eq!((back.x, back.y), (1920, -200));
    }

    #[test]
    fn shifting_sources_moves_the_target_to_the_origin_and_skips_other_modes() {
        let source = |x, y| {
            let mut mode = DISPLAYCONFIG_MODE_INFO {
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                ..Default::default()
            };
            mode.Anonymous.sourceMode.position = POINTL { x, y };
            mode
        };
        let mut modes = [
            source(0, 0),
            source(1920, -200),
            DISPLAYCONFIG_MODE_INFO::default(),
        ];

        shift_sources(&mut modes, POINTL { x: 1920, y: -200 });

        let positions = modes
            .iter()
            .take(2)
            .map(|mode| {
                let position = unsafe { mode.Anonymous.sourceMode.position };
                (position.x, position.y)
            })
            .collect::<Vec<_>>();
        assert_eq!(positions, [(-1920, 200), (0, 0)]);
        assert_ne!(modes[2].infoType, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE);
    }

    #[test]
    fn successful_and_restart_results_are_outcomes() {
        assert_eq!(
            map_change_result(DISP_CHANGE_SUCCESSFUL),
            Ok(ChangeOutcome::Applied)
        );
        assert_eq!(
            map_change_result(DISP_CHANGE_RESTART),
            Ok(ChangeOutcome::RestartRequired)
        );
    }

    #[test]
    fn driver_failures_are_mapped_without_calling_windows() {
        assert_eq!(
            map_change_result(DISP_CHANGE_BADMODE),
            Err(ChangeError::BadMode)
        );
        assert_eq!(
            map_change_result(DISP_CHANGE_NOTUPDATED),
            Err(ChangeError::NotUpdated)
        );
        assert_eq!(
            map_change_result(DISP_CHANGE(42)),
            Err(ChangeError::Unknown(42))
        );
    }
}

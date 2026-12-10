//! A software screen area. Display drivers cannot offset a lower resolution, so
//! the monitor keeps its mode, everything outside the area is covered in black,
//! maximized windows are held inside the area through the work area and the
//! monitor's taskbar is moved to the area's edge so it stays on the picture.

use std::{
    fs, ptr,
    sync::{Mutex, PoisonError, mpsc},
    thread,
};

use serde::{Deserialize, Serialize};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            BLACK_BRUSH, GetMonitorInfoW, GetStockObject, HBRUSH, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MonitorFromRect,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowExW,
            GetMessageW, GetWindowRect, IDC_ARROW, LoadCursorW, MSG, PostThreadMessageW,
            RegisterClassW, SPI_SETWORKAREA, SPIF_SENDCHANGE, SWP_NOACTIVATE, SWP_NOZORDER,
            SetTimer, SetWindowPos, SystemParametersInfoW, WM_QUIT, WM_TIMER, WNDCLASSW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        },
    },
    core::w,
};

use crate::display::Bounds;

const WORK_AREA_FILE: &str = "work-area.txt";
const TASKBAR_FILE: &str = "taskbar.txt";
/// How often the taskbar is checked; Explorer may move it back on its own.
const FOLLOW_MS: u32 = 500;
/// Keeps a dragged area from collapsing to nothing.
pub(crate) const MIN_SIZE: u32 = 320;

/// Where the smaller picture sits on the monitor.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum Placement {
    /// No emulation: the display driver decides, as with any resolution change.
    #[default]
    Driver,
    Center,
    Top,
    Custom,
}

impl Placement {
    pub(crate) const ALL: [Self; 4] = [Self::Driver, Self::Center, Self::Top, Self::Custom];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Driver => "Driver",
            Self::Center => "Centered",
            Self::Top => "Top",
            Self::Custom => "Custom",
        }
    }
}

/// The rectangle a game gets on its monitor, relative to the monitor's top-left.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct ScreenArea {
    pub placement: Placement,
    /// 0 means "not chosen yet": the whole monitor.
    pub width: u32,
    pub height: u32,
    /// Only `Placement::Custom` uses the offset.
    pub x: i32,
    pub y: i32,
}

impl Default for ScreenArea {
    fn default() -> Self {
        Self {
            placement: Placement::Driver,
            width: 0,
            height: 0,
            x: 0,
            y: 0,
        }
    }
}

impl ScreenArea {
    pub(crate) fn is_active(&self) -> bool {
        self.placement != Placement::Driver
    }

    /// Switches placement without making the picture jump: a first area starts at
    /// `preferred`, and Custom starts where the preset had put it.
    pub(crate) fn select(&mut self, placement: Placement, monitor: Bounds, preferred: (u32, u32)) {
        if self.width == 0 || self.height == 0 {
            (self.width, self.height) = preferred;
        }
        if placement == Placement::Custom && self.placement != Placement::Custom {
            (self.x, self.y) = self.offset_on(monitor);
        }
        self.placement = placement;
    }

    /// The size on this monitor, never larger than it.
    pub(crate) fn size_on(&self, monitor: Bounds) -> (u32, u32) {
        let fit = |size: u32, limit: u32| match size {
            0 => limit,
            size => size.max(MIN_SIZE).min(limit),
        };
        (
            fit(self.width, monitor.width),
            fit(self.height, monitor.height),
        )
    }

    /// The offset inside the monitor that this placement resolves to.
    pub(crate) fn offset_on(&self, monitor: Bounds) -> (i32, i32) {
        let (width, height) = self.size_on(monitor);
        let free_x = (monitor.width - width) as i32;
        let free_y = (monitor.height - height) as i32;
        match self.placement {
            Placement::Custom => (self.x.clamp(0, free_x), self.y.clamp(0, free_y)),
            Placement::Top => (free_x / 2, 0),
            Placement::Driver | Placement::Center => (free_x / 2, free_y / 2),
        }
    }

    /// The area in virtual-desktop coordinates.
    pub(crate) fn bounds(&self, monitor: Bounds) -> Bounds {
        let (width, height) = self.size_on(monitor);
        let (x, y) = self.offset_on(monitor);
        Bounds {
            x: monitor.x + x,
            y: monitor.y + y,
            width,
            height,
        }
    }
}

/// The strips of the monitor that the area leaves uncovered.
fn mask_rects(monitor: Bounds, area: Bounds) -> Vec<Bounds> {
    let right = area.x + area.width as i32;
    let bottom = area.y + area.height as i32;
    let monitor_right = monitor.x + monitor.width as i32;
    let monitor_bottom = monitor.y + monitor.height as i32;
    [
        (monitor.x, monitor.y, monitor_right, area.y),
        (monitor.x, bottom, monitor_right, monitor_bottom),
        (monitor.x, area.y, area.x, bottom),
        (right, area.y, monitor_right, bottom),
    ]
    .into_iter()
    .filter(|&(left, top, right, bottom)| right > left && bottom > top)
    .map(|(left, top, right, bottom)| Bounds {
        x: left,
        y: top,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
    .collect()
}

struct Masks {
    thread_id: u32,
    thread: thread::JoinHandle<()>,
}

impl Masks {
    fn stop(self) {
        // SAFETY: posting WM_QUIT to a thread id is always sound; a thread that
        // already ended makes it fail, which is fine.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        let _ = self.thread.join();
    }
}

/// One monitor's covers and the work area they replaced.
struct Held {
    key: String,
    masks: Masks,
    /// Set once the work area was shrunk, so it can be handed back.
    original: Option<RECT>,
}

static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());

/// Taskbars moved into an area, as they were before. Also kept on disk so the
/// next start can put them back after a crash.
static MOVED_TASKBARS: Mutex<Vec<RECT>> = Mutex::new(Vec::new());

fn held() -> std::sync::MutexGuard<'static, Vec<Held>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Covers everything on `monitor` outside `area` and keeps maximized windows in
/// it. `key` names the monitor so several can hold an area at once.
pub(crate) fn apply(key: &str, monitor: Bounds, area: Bounds) -> Result<(), String> {
    release_key(key);
    let rects = mask_rects(monitor, area);
    if rects.is_empty() {
        return Ok(());
    }

    let (ready, ready_rx) = mpsc::channel();
    let thread = thread::spawn(move || run_masks(&rects, monitor, area, &ready));
    let thread_id = ready_rx
        .recv()
        .map_err(|_| "The screen-area covers could not start.".to_owned())??;

    let mut held = held();
    held.push(Held {
        key: key.to_owned(),
        masks: Masks { thread_id, thread },
        original: work_area_near(area),
    });
    if held.last().is_some_and(|entry| entry.original.is_some()) {
        // Written before the change so a crash can still hand the work area back.
        // ponytail: a failed work-area change only affects maximized windows, so it stays silent.
        if !write_record(&held) || set_work_area(rect_of(area)).is_err() {
            if let Some(entry) = held.last_mut() {
                entry.original = None;
            }
            write_record(&held);
        }
    }
    Ok(())
}

/// Removes one monitor's covers and gives its work area back.
pub(crate) fn release_key(key: &str) {
    let entry = {
        let mut held = held();
        held.iter()
            .position(|entry| entry.key == key)
            .map(|index| held.remove(index))
    };
    let Some(entry) = entry else {
        return;
    };
    entry.masks.stop();
    if let Some(original) = entry.original
        && set_work_area(original).is_err()
    {
        // Keep the record so the next start can try again.
        return;
    }
    write_record(&held());
}

/// Removes every cover and gives the work areas back. Safe to call at any time,
/// including at startup after a crash left a work area changed.
pub(crate) fn release() {
    let entries: Vec<Held> = held().drain(..).collect();
    for entry in entries {
        entry.masks.stop();
    }
    moved_taskbars().clear();
    restore_recorded();
}

/// Puts back the taskbars and work areas written on disk. It takes no lock and
/// joins no thread, so a panic hook can call it; the covers die with the process.
pub(crate) fn restore_recorded() {
    restore_recorded_taskbars();

    let Some(path) = crate::gui::recovery_file(WORK_AREA_FILE) else {
        return;
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    // Every record is tried; one that fails stays on disk for the next start.
    let failed: Vec<RECT> = parse_records(&text)
        .into_iter()
        .filter(|&rect| set_work_area(rect).is_err())
        .collect();
    if failed.is_empty() {
        let _ = fs::remove_file(path);
    } else {
        let _ = fs::write(path, record_of(&failed));
    }
}

unsafe extern "system" fn cover_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: forwards the untouched arguments Windows supplied to this callback.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn run_masks(
    rects: &[Bounds],
    monitor: Bounds,
    area: Bounds,
    ready: &mpsc::Sender<Result<u32, String>>,
) {
    let class = w!("BorderlessGamingAreaCover");
    // SAFETY: plain Win32 window creation on this thread, which owns the
    // windows and the message loop that serves them.
    unsafe {
        let instance = GetModuleHandleW(None).map(|module| HINSTANCE(module.0));
        let Ok(instance) = instance else {
            let _ = ready.send(Err(
                "Windows did not provide the application handle.".to_owned()
            ));
            return;
        };
        // A second registration fails harmlessly: the class already exists.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(cover_proc),
            hInstance: instance,
            lpszClassName: class,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        });

        let windows: Vec<HWND> = rects
            .iter()
            .filter_map(|rect| {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class,
                    w!(""),
                    WS_POPUP | WS_VISIBLE,
                    rect.x,
                    rect.y,
                    rect.width as i32,
                    rect.height as i32,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .ok()
            })
            .collect();
        if windows.len() != rects.len() {
            for window in windows {
                let _ = DestroyWindow(window);
            }
            let _ = ready.send(Err(
                "Windows could not create the screen-area covers.".to_owned()
            ));
            return;
        }

        let _ = ready.send(Ok(GetCurrentThreadId()));
        // The first check comes after `apply` has set the work area, which the
        // taskbar then shrinks.
        let mut follower = Follower {
            monitor: rect_of(monitor),
            area: rect_of(area),
            original: None,
        };
        SetTimer(None, 0, FOLLOW_MS, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if message.message == WM_TIMER {
                follower.follow();
            } else {
                DispatchMessageW(&message);
            }
        }
        follower.restore();
        for window in windows {
            let _ = DestroyWindow(window);
        }
    }
}

/// Keeps one monitor's taskbar at the edge of the area, not of the monitor.
struct Follower {
    monitor: RECT,
    area: RECT,
    /// Where the taskbar was before it was moved.
    original: Option<RECT>,
}

impl Follower {
    fn follow(&mut self) {
        let Some((window, current)) = taskbar_on(self.monitor) else {
            return;
        };
        // An auto-hide taskbar animates itself; it stays where Explorer puts it.
        let docked = if crate::app::taskbar_auto_hide_enabled() {
            None
        } else {
            dock_in_area(self.original.unwrap_or(current), self.monitor, self.area)
        };
        match (docked, self.original) {
            (Some((rect, work)), original) => {
                if original.is_none() {
                    // Written before the move so a crash can still put it back.
                    self.original = Some(current);
                    remember(current);
                }
                if rect != current {
                    move_to(window, rect);
                }
                if original.is_none() || rect != current {
                    let _ = set_work_area(work);
                }
            }
            (None, Some(_)) => {
                self.restore();
                let _ = set_work_area(self.area);
            }
            (None, None) => {}
        }
    }

    fn restore(&mut self) {
        let Some(original) = self.original.take() else {
            return;
        };
        let found = taskbar_on(self.monitor);
        if let Some((window, _)) = found {
            move_to(window, original);
        }
        // A missing window means Explorer is not back yet. The disk record stays
        // so the next start can still put the taskbar back.
        if !taskbar_record_survives(true, found.is_some()) {
            forget(original);
        }
    }
}

/// The taskbar sitting on this monitor, with its rectangle. The primary taskbar
/// and the ones on other displays have different window classes, and Explorer
/// can recreate them, so they are looked up again every time.
fn taskbar_on(monitor: RECT) -> Option<(HWND, RECT)> {
    [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")]
        .into_iter()
        .flat_map(|class| {
            let mut after = None;
            std::iter::from_fn(move || {
                // SAFETY: plain window lookup by class name.
                let window = unsafe { FindWindowExW(None, after, class, None) }.ok()?;
                after = Some(window);
                Some(window)
            })
        })
        .find_map(|window| {
            let mut rect = RECT::default();
            // SAFETY: the pointer refers to a local that outlives the call.
            unsafe { GetWindowRect(window, &mut rect) }.ok()?;
            let (x, y) = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
            let inside = (monitor.left..monitor.right).contains(&x)
                && (monitor.top..monitor.bottom).contains(&y);
            inside.then_some((window, rect))
        })
}

fn move_to(window: HWND, rect: RECT) {
    // SAFETY: moves and resizes a window this process does not own; Windows
    // validates the handle.
    let _ = unsafe {
        SetWindowPos(
            window,
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

/// Where a taskbar that sits flush against an edge of `monitor` goes so it sits
/// against the same edge of `area`, and the work area left once it is there.
/// `None` when the taskbar floats free of the monitor's edges.
fn dock_in_area(taskbar: RECT, monitor: RECT, area: RECT) -> Option<(RECT, RECT)> {
    let (width, height) = (taskbar.right - taskbar.left, taskbar.bottom - taskbar.top);
    let (mut docked, mut work) = (area, area);
    if width >= height {
        if taskbar.bottom == monitor.bottom {
            docked.top = area.bottom - height;
            work.bottom = docked.top;
        } else if taskbar.top == monitor.top {
            docked.bottom = area.top + height;
            work.top = docked.bottom;
        } else {
            return None;
        }
    } else if taskbar.left == monitor.left {
        docked.right = area.left + width;
        work.left = docked.right;
    } else if taskbar.right == monitor.right {
        docked.left = area.right - width;
        work.right = docked.left;
    } else {
        return None;
    }
    Some((docked, work))
}

fn moved_taskbars() -> std::sync::MutexGuard<'static, Vec<RECT>> {
    MOVED_TASKBARS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn remember(original: RECT) {
    let mut moved = moved_taskbars();
    moved.push(original);
    write_taskbar_record(&moved);
}

fn forget(original: RECT) {
    let mut moved = moved_taskbars();
    if let Some(index) = moved.iter().position(|&rect| rect == original) {
        moved.remove(index);
    }
    write_taskbar_record(&moved);
}

/// Saves every moved taskbar on disk; an empty list removes the record.
fn write_taskbar_record(moved: &[RECT]) {
    let Some(path) = crate::gui::recovery_file(TASKBAR_FILE) else {
        return;
    };
    if moved.is_empty() {
        let _ = fs::remove_file(path);
    } else {
        let _ = fs::write(path, record_of(moved));
    }
}

/// Puts back the taskbars a crashed run left at an area's edge. A record that no
/// longer fits a monitor edge (the display changed since) is dropped.
fn restore_recorded_taskbars() {
    let Some(path) = crate::gui::recovery_file(TASKBAR_FILE) else {
        return;
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let mut retry = Vec::new();
    for original in parse_records(&text) {
        let Some(info) = monitor_info_near(original) else {
            continue;
        };
        let fits = dock_in_area(original, info.rcMonitor, info.rcMonitor).is_some();
        let window = fits.then(|| taskbar_on(info.rcMonitor)).flatten();
        if let Some((window, _)) = window {
            move_to(window, original);
        }
        if taskbar_record_survives(fits, window.is_some()) {
            retry.push(original);
        }
    }
    if retry.is_empty() {
        let _ = fs::remove_file(path);
    } else {
        let _ = fs::write(path, record_of(&retry));
    }
}

/// Keep the record when the taskbar still belongs on a monitor edge but its
/// window is not there yet. A record that no longer fits an edge is dropped.
fn taskbar_record_survives(fits_edge: bool, window_found: bool) -> bool {
    fits_edge && !window_found
}

/// The work area of the monitor that holds `area`.
fn work_area_near(area: Bounds) -> Option<RECT> {
    monitor_info_near(rect_of(area)).map(|info| info.rcWork)
}

/// The monitor that holds `target`, or the nearest one.
fn monitor_info_near(target: RECT) -> Option<MONITORINFO> {
    // SAFETY: the pointers refer to locals that outlive the calls.
    unsafe {
        let monitor = MonitorFromRect(&target, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info)
    }
}

/// Saves every held original on disk; an empty list removes the record.
fn write_record(held: &[Held]) -> bool {
    let Some(path) = crate::gui::recovery_file(WORK_AREA_FILE) else {
        return false;
    };
    let originals: Vec<RECT> = held.iter().filter_map(|entry| entry.original).collect();
    if originals.is_empty() {
        let _ = fs::remove_file(path);
        return true;
    }
    fs::write(path, record_of(&originals)).is_ok()
}

fn set_work_area(mut rect: RECT) -> windows::core::Result<()> {
    // SAFETY: SPI_SETWORKAREA reads one RECT from the pointer during the call.
    unsafe {
        SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some(ptr::from_mut(&mut rect).cast()),
            SPIF_SENDCHANGE,
        )
    }
}

fn rect_of(bounds: Bounds) -> RECT {
    RECT {
        left: bounds.x,
        top: bounds.y,
        right: bounds.x + bounds.width as i32,
        bottom: bounds.y + bounds.height as i32,
    }
}

/// One `left top right bottom` line per work area.
fn record_of(rects: &[RECT]) -> String {
    rects
        .iter()
        .map(|rect| {
            format!(
                "{} {} {} {}\n",
                rect.left, rect.top, rect.right, rect.bottom
            )
        })
        .collect()
}

fn parse_records(text: &str) -> Vec<RECT> {
    text.lines()
        .filter_map(|line| {
            let numbers: Vec<i32> = line
                .split_whitespace()
                .filter_map(|number| number.parse().ok())
                .collect();
            match numbers[..] {
                [left, top, right, bottom] => Some(RECT {
                    left,
                    top,
                    right,
                    bottom,
                }),
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: Bounds = Bounds {
        x: 1920,
        y: 0,
        width: 1920,
        height: 1080,
    };

    fn area(placement: Placement, width: u32, height: u32) -> ScreenArea {
        ScreenArea {
            placement,
            width,
            height,
            x: 40,
            y: 5_000,
        }
    }

    #[test]
    fn presets_center_horizontally_and_pin_the_top_or_the_middle() {
        let top = area(Placement::Top, 1600, 900).bounds(MONITOR);
        assert_eq!((top.x, top.y), (1920 + 160, 0));

        let center = area(Placement::Center, 1600, 900).bounds(MONITOR);
        assert_eq!((center.x, center.y), (1920 + 160, 90));
    }

    #[test]
    fn custom_offsets_and_sizes_are_kept_inside_the_monitor() {
        let custom = area(Placement::Custom, 1600, 900).bounds(MONITOR);
        assert_eq!((custom.x, custom.y), (1920 + 40, 180));

        let huge = area(Placement::Custom, 9_999, 10).bounds(MONITOR);
        assert_eq!((huge.width, huge.height), (1920, MIN_SIZE));
        assert_eq!(area(Placement::Center, 0, 0).bounds(MONITOR), MONITOR);
    }

    #[test]
    fn covers_and_area_tile_the_monitor_exactly() {
        let inside = area(Placement::Custom, 1600, 900).bounds(MONITOR);
        let covered: u64 = mask_rects(MONITOR, inside)
            .iter()
            .map(|rect| u64::from(rect.width) * u64::from(rect.height))
            .sum();
        let total = u64::from(MONITOR.width) * u64::from(MONITOR.height);
        assert_eq!(
            covered + u64::from(inside.width) * u64::from(inside.height),
            total
        );
        assert!(mask_rects(MONITOR, MONITOR).is_empty());
    }

    #[test]
    fn choosing_custom_keeps_the_preset_position() {
        let mut shown = ScreenArea::default();
        shown.select(Placement::Top, MONITOR, (1600, 900));
        assert_eq!(
            shown.bounds(MONITOR),
            area(Placement::Top, 1600, 900).bounds(MONITOR)
        );

        shown.select(Placement::Custom, MONITOR, (800, 600));
        assert_eq!((shown.width, shown.x, shown.y), (1600, 160, 0));
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn the_taskbar_moves_to_the_same_edge_of_the_area() {
        let monitor = rect(0, 0, 3440, 1440);
        let bottom = rect(0, 1392, 3440, 1440);

        // A shorter area at the top: the taskbar sits at its bottom, work area above it.
        let (docked, work) = dock_in_area(bottom, monitor, rect(0, 0, 3440, 1100)).unwrap();
        assert_eq!((docked.top, docked.bottom), (1052, 1100));
        assert_eq!((docked.left, docked.right), (0, 3440));
        assert_eq!((work.top, work.bottom), (0, 1052));

        // A narrower area: the taskbar shrinks to its width.
        let (docked, _) = dock_in_area(bottom, monitor, rect(400, 100, 3040, 1340)).unwrap();
        assert_eq!((docked.left, docked.right), (400, 3040));
        assert_eq!((docked.top, docked.bottom), (1292, 1340));

        // A taskbar at the top keeps its place at the top of the area.
        let (docked, work) =
            dock_in_area(rect(0, 0, 3440, 48), monitor, rect(0, 200, 3440, 1440)).unwrap();
        assert_eq!((docked.top, docked.bottom, work.top), (200, 248, 248));

        // Vertical ones keep their width on the left or right of the area.
        let (docked, work) =
            dock_in_area(rect(0, 0, 60, 1440), monitor, rect(100, 0, 3000, 1440)).unwrap();
        assert_eq!((docked.left, docked.right, work.left), (100, 160, 160));
        let (docked, work) =
            dock_in_area(rect(3380, 0, 3440, 1440), monitor, rect(100, 0, 3000, 1440)).unwrap();
        assert_eq!((docked.left, docked.right, work.right), (2940, 3000, 2940));
    }

    #[test]
    fn a_floating_taskbar_is_left_alone() {
        let monitor = rect(0, 0, 1920, 1080);
        assert!(dock_in_area(rect(100, 900, 1800, 1000), monitor, monitor).is_none());
        assert!(dock_in_area(rect(0, 1032, 1920, 1080), monitor, monitor).is_some());
    }

    #[test]
    fn a_taskbar_record_waits_until_its_window_is_back() {
        assert!(taskbar_record_survives(true, false));
        assert!(!taskbar_record_survives(true, true));
        assert!(!taskbar_record_survives(false, false));
    }

    #[test]
    fn work_area_records_round_trip_one_line_per_monitor() {
        let rects = [
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            RECT {
                left: -2560,
                top: 0,
                right: 0,
                bottom: 1400,
            },
        ];
        let parsed = parse_records(&record_of(&rects));
        assert_eq!(parsed.len(), 2);
        assert_eq!((parsed[1].left, parsed[1].bottom), (-2560, 1400));
        assert!(parse_records("garbage\n1 2 3").is_empty());
    }
}

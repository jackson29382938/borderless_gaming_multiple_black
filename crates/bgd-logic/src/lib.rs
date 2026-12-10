//! Decisions that do not call Windows, so they can be tested on any host.
//!
//! The desktop crate asks these functions what to do, then performs the Win32
//! calls. `CreatedAt` is the process table those calls stand in for.

pub mod boost;
pub mod desktop;
#[cfg(test)]
mod fake;
pub mod hotkey;
pub mod launch;
pub mod model;
pub mod records;
pub mod settings;
pub mod shortcut;

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Creation time of a process, in Windows FILETIME units. A test double or a
/// live process table both answer this.
pub trait CreatedAt {
    fn created(&self, pid: u32) -> Option<u64>;
}

impl<F> CreatedAt for F
where
    F: Fn(u32) -> Option<u64>,
{
    fn created(&self, pid: u32) -> Option<u64> {
        self(pid)
    }
}

/// Something that has the creation time `expand_children` compares.
pub trait Stamped {
    fn created(&self) -> u64;
}

impl Stamped for u64 {
    fn created(&self) -> u64 {
        *self
    }
}

/// An empty Toolhelp snapshot is a failed read. A live machine always lists
/// at least the caller.
pub fn snapshot_if_listed<T>(processes: Vec<T>) -> Option<Vec<T>> {
    (!processes.is_empty()).then_some(processes)
}

/// Add children whose parent is already in `family`.
///
/// A child created in the same clock tick counts: Windows creation times are
/// coarse. A reused pid is older than the new parent, so it stays out.
pub fn expand_children<T: Copy + Stamped>(
    family: &mut HashMap<u32, T>,
    processes: &[(u32, u32)],
    mut identify: impl FnMut(u32) -> Option<T>,
) {
    while processes.iter().any(|&(pid, parent)| {
        !family.contains_key(&pid)
            && family.get(&parent).copied().is_some_and(|parent_id| {
                identify(pid).is_some_and(|child| {
                    child.created() >= parent_id.created() && family.insert(pid, child).is_none()
                })
            })
    }) {}
}

/// One program that has a game-sized window, reduced to the numbers the picker uses.
#[derive(Clone, Copy, Debug)]
pub struct BusyWindow {
    pub polls: u32,
    pub busy: f64,
    pub area: i64,
    /// This is the exe a previous run of the shortcut already found.
    pub expected: bool,
}

const MEASURED: u32 = 5;
const LONE: u32 = 20;
const GIVE_UP: u32 = 45;
const IDLE: f64 = 5.0;
const MARGIN: f64 = 2.0;

fn mean(window: &BusyWindow) -> f64 {
    window.busy / f64::from(window.polls.max(1))
}

/// The index of the game, or `None` to keep watching.
pub fn choose_busy(candidates: &[BusyWindow]) -> Option<usize> {
    if let Some(known) = candidates
        .iter()
        .position(|candidate| candidate.polls >= 1 && candidate.expected)
    {
        return Some(known);
    }
    let best = (0..candidates.len()).max_by(|&a, &b| {
        let (a, b) = (&candidates[a], &candidates[b]);
        mean(a).total_cmp(&mean(b)).then(a.area.cmp(&b.area))
    })?;
    let lead = &candidates[best];
    if lead.polls >= GIVE_UP {
        return Some(best);
    }
    if candidates
        .iter()
        .any(|candidate| candidate.polls < MEASURED)
    {
        return None;
    }
    let rival = (0..candidates.len())
        .filter(|&index| index != best)
        .map(|index| mean(&candidates[index]))
        .fold(0.0, f64::max);
    let patience = if candidates.len() == 1 {
        LONE
    } else {
        MEASURED
    };
    let clear = mean(lead) >= IDLE && mean(lead) >= MARGIN * rival;
    (clear && lead.polls >= patience).then_some(best)
}

/// Where a click on the mode button is, before Windows is touched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SwitchPhase {
    EnterPressed(f64),
    ApplyingGaming(f64),
    RestorePressed(f64),
    ApplyingDesktop(f64),
}

/// What the UI thread should do with that phase on this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SwitchStep {
    /// The click animation is still running.
    RepaintSoon,
    ShowActivating(f64),
    ApplyGaming,
    ShowRestoring(f64),
    ApplyDesktop,
    /// The phase does not match the mode anymore.
    Drop,
}

pub fn switch_step(gaming: bool, phase: SwitchPhase, now: f64, anim_secs: f64) -> SwitchStep {
    let finished = |at: f64| now - at >= anim_secs;
    match (gaming, phase) {
        (false, SwitchPhase::EnterPressed(at)) if finished(at) => SwitchStep::ShowActivating(at),
        (false, SwitchPhase::EnterPressed(_)) => SwitchStep::RepaintSoon,
        (false, SwitchPhase::ApplyingGaming(_)) => SwitchStep::ApplyGaming,
        (true, SwitchPhase::RestorePressed(at)) if finished(at) => SwitchStep::ShowRestoring(at),
        (true, SwitchPhase::RestorePressed(_)) => SwitchStep::RepaintSoon,
        (true, SwitchPhase::ApplyingDesktop(_)) => SwitchStep::ApplyDesktop,
        _ => SwitchStep::Drop,
    }
}

/// What to do when a watched process exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitAction {
    Ignore,
    /// A mode switch is already on screen. Ask again when it is idle.
    Defer,
    StartRestore,
}

pub fn game_exit_action(
    gaming: bool,
    switch_busy: bool,
    watched: Option<u32>,
    exited: u32,
) -> ExitAction {
    if watched != Some(exited) || !gaming {
        return ExitAction::Ignore;
    }
    if switch_busy {
        ExitAction::Defer
    } else {
        ExitAction::StartRestore
    }
}

/// Saved id, otherwise the first monitor. `None` when nothing is attached.
/// What a request to switch modes does right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleRequest {
    Start,
    /// A background cleanup (freeze, quit, trim) is running: switch when it ends,
    /// so Desktop Mode never resumes apps that are still being frozen.
    Queue,
    /// A switch is already under way; a second press must not bounce it back.
    Ignore,
}

pub fn toggle_request(switching: bool, cleanup_running: bool) -> ToggleRequest {
    if switching {
        ToggleRequest::Ignore
    } else if cleanup_running {
        ToggleRequest::Queue
    } else {
        ToggleRequest::Start
    }
}

/// What a tray Quit does now. It always restores Desktop Mode before closing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitStep {
    Now,
    /// A switch still in its button animation has not changed Windows yet:
    /// drop it and quit, rather than enter Gaming Mode (and launch the game)
    /// only to restore it again.
    CancelSwitch,
    /// A background cleanup is running: quit when it ends, so Desktop Mode
    /// does not resume apps that are still being frozen.
    Wait,
}

pub fn quit_step(switching: bool, cleanup_running: bool) -> QuitStep {
    if cleanup_running {
        QuitStep::Wait
    } else if switching {
        QuitStep::CancelSwitch
    } else {
        QuitStep::Now
    }
}

pub fn pick_by_id<'a, T>(
    items: &'a [T],
    saved: Option<&str>,
    id_of: impl Fn(&T) -> &str,
) -> Option<&'a T> {
    saved
        .and_then(|saved| items.iter().find(|item| id_of(item) == saved))
        .or_else(|| items.first())
}

/// A crash mid-switch left this marker, and the saved mode is still Gaming,
/// so the next start must finish restoring the desktop. A marker with Desktop
/// already saved means Windows was not changed yet.
pub fn should_finish_desktop_restore(marker_present: bool, gaming_saved: bool) -> bool {
    marker_present && gaming_saved
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Whether the screen-area covers should change visibility, given the monitor
/// they were laid out for and the monitor now found at that spot (`None` when
/// Windows reports none). `Some(false)` hides them: the monitor was unplugged,
/// moved, or changed resolution or scale, so the black covers would sit over the
/// wrong pixels, possibly on another screen. `Some(true)` shows them again once the
/// same monitor is back. `None` leaves them as they are.
pub fn cover_visibility(expected: Rect, actual: Option<Rect>, shown: bool) -> Option<bool> {
    let matches = actual == Some(expected);
    (matches != shown).then_some(matches)
}

/// The saved Gaming Mode display is set but not attached, so the first monitor
/// stands in for it. The caller says so rather than silently using another screen.
pub fn saved_monitor_missing<'a>(
    saved: Option<&str>,
    mut attached: impl Iterator<Item = &'a str>,
) -> bool {
    saved.is_some_and(|saved| attached.all(|id| id != saved))
}

/// Whether the panic hook should undo what the recovery files record. With
/// `panic = "abort"` (release) any panic ends the process, so always. With
/// unwinding (debug) only a panic on the UI thread ends the app; a worker thread
/// panicking leaves Gaming Mode running and must not have its state pulled away.
pub fn panic_should_restore(aborts: bool, on_main_thread: bool) -> bool {
    aborts || on_main_thread
}

/// Average that does not overflow when the two edges are far apart.
pub fn midpoint(a: i32, b: i32) -> i32 {
    ((i64::from(a) + i64::from(b)) / 2) as i32
}

/// Where a taskbar flush with a monitor edge sits on the same edge of `area`.
/// `None` when the bar floats. The second rect is the work area that remains.
pub fn dock_in_area(taskbar: Rect, monitor: Rect, area: Rect) -> Option<(Rect, Rect)> {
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

/// Keep the on-disk taskbar record when it still belongs on an edge but the
/// window is not there yet.
pub fn taskbar_record_survives(fits_edge: bool, window_found: bool) -> bool {
    fits_edge && !window_found
}

/// The borderless window's previous frame, so a restart can still put it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowFrame {
    pub pid: u32,
    pub created: u64,
    pub style: i64,
    pub ex_style: i64,
    pub show_cmd: u32,
    pub flags: u32,
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// The window that was made borderless. Older records lack it; readers
    /// that predate it ignore the extra number.
    pub hwnd: Option<u64>,
}

pub fn format_frame(frame: &WindowFrame) -> String {
    let hwnd = frame
        .hwnd
        .map(|hwnd| format!(" {hwnd}"))
        .unwrap_or_default();
    format!(
        "{} {} {} {} {} {} {} {} {} {} {} {} {} {}{hwnd}\n",
        frame.pid,
        frame.created,
        frame.style,
        frame.ex_style,
        frame.show_cmd,
        frame.flags,
        frame.min_x,
        frame.min_y,
        frame.max_x,
        frame.max_y,
        frame.left,
        frame.top,
        frame.right,
        frame.bottom
    )
}

pub fn parse_frame(text: &str) -> Option<WindowFrame> {
    let mut numbers = text.split_whitespace();
    let mut take = || -> Option<i64> { numbers.next()?.parse().ok() };
    Some(WindowFrame {
        pid: u32::try_from(take()?).ok()?,
        created: u64::try_from(take()?).ok()?,
        style: take()?,
        ex_style: take()?,
        show_cmd: u32::try_from(take()?).ok()?,
        flags: u32::try_from(take()?).ok()?,
        min_x: i32::try_from(take()?).ok()?,
        min_y: i32::try_from(take()?).ok()?,
        max_x: i32::try_from(take()?).ok()?,
        max_y: i32::try_from(take()?).ok()?,
        left: i32::try_from(take()?).ok()?,
        top: i32::try_from(take()?).ok()?,
        right: i32::try_from(take()?).ok()?,
        bottom: i32::try_from(take()?).ok()?,
        hwnd: take()
            .and_then(|hwnd| u64::try_from(hwnd).ok())
            .filter(|&hwnd| hwnd != 0),
    })
}

/// A top-level window as the frame restore sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: u64,
    pub pid: u32,
    /// Unowned and not a tool window.
    pub app: bool,
    pub area: i64,
}

/// Which window gets a saved frame back: the very window that was made
/// borderless while it still belongs to the process, else that process's main
/// window (app windows first, then the biggest), never a splash or overlay
/// merely because it was listed first.
pub fn frame_window(saved: Option<u64>, pid: u32, windows: &[WindowInfo]) -> Option<u64> {
    let own = || windows.iter().filter(|window| window.pid == pid);
    saved
        .and_then(|hwnd| own().find(|window| window.hwnd == hwnd))
        .or_else(|| own().max_by_key(|window| (window.app, window.area)))
        .map(|window| window.hwnd)
}

/// Whether `path` lies inside the folder `dir` (Windows rules: case and slash
/// direction ignored). `C:\WindowsGames\x.exe` is not inside `C:\Windows`.
pub fn is_inside_dir(path: &str, dir: &str) -> bool {
    let normalize = |text: &str| text.replace('/', "\\").to_lowercase();
    let (path, dir) = (normalize(path), normalize(dir));
    let dir = dir.trim_end_matches('\\');
    !dir.is_empty()
        && path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// Adds a message to the on-screen error list unless it is already shown, so a
/// failure that repeats on every attempt is listed (and logged) once. Returns
/// whether it was added.
pub fn push_unique(errors: &mut Vec<String>, error: String) -> bool {
    let new = !errors.contains(&error);
    if new {
        errors.push(error);
    }
    new
}

/// Whether a held message is news: the first one, or different from the one
/// already shown. Used to log a retried resolution change once per failure.
pub fn is_new_message(current: Option<&str>, next: &str) -> bool {
    current != Some(next)
}

/// `mode-state.ron` becomes `mode-state.ron.bad` so a broken file is kept
/// for the bug report and the next start can write a fresh one.
pub fn quarantine_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bad");
    path.with_file_name(name)
}

const LOG_MAX_BYTES: u64 = 256 * 1024;

pub fn format_log_line(unix_secs: u64, level: &str, message: &str) -> String {
    format!(
        "{{\"ts\":\"{}\",\"level\":\"{}\",\"msg\":\"{}\"}}\n",
        format_unix_utc(unix_secs),
        json_escape(level),
        json_escape(message)
    )
}

pub fn format_unix_utc(secs: u64) -> String {
    let days = secs / 86_400;
    let time = secs % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        (time / 60) % 60,
        time % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil_from_days, public domain. Days since 1970-01-01.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // Any other control character would make the line invalid JSON.
            ch if u32::from(ch) < 0x20 || ch == '\u{7f}' => {
                out.push_str(&format!("\\u{:04x}", u32::from(ch)));
            }
            ch => out.push(ch),
        }
    }
    out
}

/// Append one JSON line, rotating to `path.1` once the file passes 256 KiB.
pub fn append_log(path: &Path, level: &str, message: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::metadata(path).is_ok_and(|meta| meta.len() >= LOG_MAX_BYTES) {
        let mut rotated = path.as_os_str().to_os_string();
        rotated.push(".1");
        let rotated = PathBuf::from(rotated);
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(path, rotated);
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format_log_line(secs, level, message).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Table(HashMap<u32, u64>);

    impl CreatedAt for Table {
        fn created(&self, pid: u32) -> Option<u64> {
            self.0.get(&pid).copied()
        }
    }

    #[test]
    fn same_tick_children_join_the_family_and_a_reused_pid_does_not() {
        let mut family = HashMap::from([(10, 30_u64)]);
        let processes = [(13, 12), (12, 10), (11, 10), (14, 10), (20, 2)];
        let table = Table(HashMap::from([
            (11, 20),
            (12, 40),
            (13, 50),
            (14, 30),
            (20, 60),
        ]));
        expand_children(&mut family, &processes, |pid| table.created(pid));
        assert_eq!(
            family
                .keys()
                .copied()
                .collect::<std::collections::HashSet<_>>(),
            std::collections::HashSet::from([10, 12, 13, 14])
        );
    }

    #[test]
    fn an_empty_snapshot_is_not_a_process_list() {
        assert!(snapshot_if_listed::<u32>(Vec::new()).is_none());
        assert_eq!(snapshot_if_listed(vec![4]), Some(vec![4]));
    }

    fn busy(polls: u32, mean: f64, expected: bool) -> BusyWindow {
        BusyWindow {
            polls,
            busy: mean * f64::from(polls.max(1)),
            area: 1,
            expected,
        }
    }

    #[test]
    fn the_busy_game_wins_and_a_remembered_exe_wins_sooner() {
        let mut addon = busy(9, 1.0, false);
        addon.area = 99;
        assert_eq!(
            choose_busy(&[addon, busy(6, 40.0, false)]),
            Some(1),
            "the busy game beats a bigger idle add-on"
        );
        assert_eq!(
            choose_busy(&[busy(9, 30.0, false), busy(1, 90.0, false)]),
            None
        );
        assert_eq!(
            choose_busy(&[busy(9, 30.0, false), busy(9, 40.0, false)]),
            None
        );
        assert_eq!(
            choose_busy(&[busy(45, 30.0, false), busy(45, 40.0, false)]),
            Some(1)
        );
        assert_eq!(choose_busy(&[busy(19, 30.0, false)]), None);
        assert_eq!(choose_busy(&[busy(20, 30.0, false)]), Some(0));
        assert_eq!(choose_busy(&[busy(30, 1.0, false)]), None);
        assert_eq!(choose_busy(&[busy(45, 1.0, false)]), Some(0));
        assert_eq!(
            choose_busy(&[busy(9, 90.0, false), busy(1, 0.0, true)]),
            Some(1)
        );
        assert_eq!(choose_busy(&[busy(0, 0.0, true)]), None);
        assert_eq!(choose_busy(&[]), None);
    }

    #[test]
    fn the_mode_button_waits_out_its_animation_then_applies() {
        let enter = SwitchPhase::EnterPressed(10.0);
        assert_eq!(
            switch_step(false, enter, 10.15, 0.16),
            SwitchStep::RepaintSoon
        );
        assert_eq!(
            switch_step(false, enter, 10.16, 0.16),
            SwitchStep::ShowActivating(10.0)
        );
        assert_eq!(
            switch_step(false, SwitchPhase::ApplyingGaming(10.0), 10.2, 0.16),
            SwitchStep::ApplyGaming
        );
        let restore = SwitchPhase::RestorePressed(3.0);
        assert_eq!(
            switch_step(true, restore, 3.16, 0.16),
            SwitchStep::ShowRestoring(3.0)
        );
        assert_eq!(
            switch_step(true, SwitchPhase::ApplyingDesktop(3.0), 4.0, 0.16),
            SwitchStep::ApplyDesktop
        );
        assert_eq!(
            switch_step(true, SwitchPhase::EnterPressed(1.0), 2.0, 0.16),
            SwitchStep::Drop
        );
        assert_eq!(
            switch_step(false, SwitchPhase::RestorePressed(1.0), 2.0, 0.16),
            SwitchStep::Drop
        );
    }

    #[test]
    fn a_game_exit_during_the_switch_is_deferred_not_dropped() {
        assert_eq!(
            game_exit_action(true, false, Some(4), 4),
            ExitAction::StartRestore
        );
        assert_eq!(game_exit_action(true, true, Some(4), 4), ExitAction::Defer);
        assert_eq!(
            game_exit_action(false, false, Some(4), 4),
            ExitAction::Ignore
        );
        assert_eq!(
            game_exit_action(true, false, Some(4), 9),
            ExitAction::Ignore
        );
        assert_eq!(game_exit_action(true, false, None, 4), ExitAction::Ignore);
    }

    #[test]
    fn an_unplugged_monitor_falls_back_to_the_first_and_an_empty_list_does_not() {
        let monitors = ["a", "b"];
        assert_eq!(pick_by_id(&monitors, Some("b"), |id| id), Some(&"b"));
        assert_eq!(pick_by_id(&monitors, Some("gone"), |id| id), Some(&"a"));
        assert_eq!(pick_by_id(&monitors, None, |id| id), Some(&"a"));
        let none: [&str; 0] = [];
        assert_eq!(pick_by_id(&none, Some("a"), |id| id), None);
    }

    #[test]
    fn only_an_interrupted_gaming_save_finishes_the_desktop_restore() {
        assert!(should_finish_desktop_restore(true, true));
        assert!(!should_finish_desktop_restore(true, false));
        assert!(!should_finish_desktop_restore(false, true));
    }

    #[test]
    fn the_taskbar_docks_to_the_same_edge_and_a_floating_bar_stays() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 3440,
            bottom: 1440,
        };
        let bottom = Rect {
            left: 0,
            top: 1392,
            right: 3440,
            bottom: 1440,
        };
        let (docked, work) = dock_in_area(
            bottom,
            monitor,
            Rect {
                left: 0,
                top: 0,
                right: 3440,
                bottom: 1100,
            },
        )
        .unwrap();
        assert_eq!((docked.top, docked.bottom), (1052, 1100));
        assert_eq!((work.top, work.bottom), (0, 1052));
        let (docked, _) = dock_in_area(
            bottom,
            monitor,
            Rect {
                left: 400,
                top: 100,
                right: 3040,
                bottom: 1340,
            },
        )
        .unwrap();
        assert_eq!((docked.left, docked.right, docked.top), (400, 3040, 1292));
        assert!(
            dock_in_area(
                Rect {
                    left: 100,
                    top: 900,
                    right: 1800,
                    bottom: 1000,
                },
                Rect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
                Rect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
            )
            .is_none()
        );
        assert!(taskbar_record_survives(true, false));
        assert!(!taskbar_record_survives(true, true));
        assert!(!taskbar_record_survives(false, false));
    }

    #[test]
    fn midpoints_do_not_wrap_when_the_edges_are_far_apart() {
        assert_eq!(midpoint(i32::MAX - 10, i32::MAX - 4), i32::MAX - 7);
        assert_eq!(midpoint(-30, 10), -10);
    }

    #[test]
    fn a_switch_asked_for_during_a_cleanup_waits_for_it() {
        assert_eq!(toggle_request(false, false), ToggleRequest::Start);
        assert_eq!(toggle_request(false, true), ToggleRequest::Queue);
        assert_eq!(toggle_request(true, false), ToggleRequest::Ignore);
        assert_eq!(toggle_request(true, true), ToggleRequest::Ignore);
    }

    #[test]
    fn a_tray_quit_waits_for_a_cleanup_but_not_for_a_button_animation() {
        assert_eq!(quit_step(false, false), QuitStep::Now);
        assert_eq!(quit_step(true, false), QuitStep::CancelSwitch);
        assert_eq!(quit_step(false, true), QuitStep::Wait);
        assert_eq!(quit_step(true, true), QuitStep::Wait);
    }

    #[test]
    fn repeated_errors_are_listed_once_in_order() {
        let mut errors = Vec::new();
        assert!(push_unique(&mut errors, "a".to_owned()));
        assert!(push_unique(&mut errors, "b".to_owned()));
        assert!(!push_unique(&mut errors, "a".to_owned()));
        assert_eq!(errors, ["a", "b"]);
    }

    #[test]
    fn a_held_message_is_news_only_when_it_changes() {
        assert!(is_new_message(None, "x"));
        assert!(!is_new_message(Some("x"), "x"));
        assert!(is_new_message(Some("x"), "y"));
    }

    #[test]
    fn a_window_frame_round_trips_and_garbage_does_not() {
        let frame = WindowFrame {
            pid: 40,
            created: 99,
            style: -1,
            ex_style: 256,
            show_cmd: 1,
            flags: 0,
            min_x: -1,
            min_y: -1,
            max_x: -1,
            max_y: -1,
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
            hwnd: None,
        };
        assert_eq!(parse_frame(&format_frame(&frame)), Some(frame));
        assert_eq!(parse_frame("nope"), None);
        assert_eq!(parse_frame("1 2 3"), None);
        let with_window = WindowFrame {
            hwnd: Some(0x0003_0c2a),
            ..frame
        };
        let text = format_frame(&with_window);
        assert_eq!(parse_frame(&text), Some(with_window));
        // A record written before the handle was saved still reads.
        assert_eq!(
            parse_frame("40 99 -1 256 1 0 -1 -1 -1 -1 10 20 30 40"),
            Some(frame)
        );
    }

    #[test]
    fn the_saved_frame_goes_back_to_the_borderless_window_not_the_first_listed() {
        let window = |hwnd, pid, app, area| WindowInfo {
            hwnd,
            pid,
            app,
            area,
        };
        let windows = [
            window(1, 7, false, 400 * 300), // overlay listed first
            window(2, 7, true, 3440 * 1440),
            window(3, 9, true, 5_000_000),
            window(4, 7, true, 800 * 600),
        ];
        assert_eq!(frame_window(Some(4), 7, &windows), Some(4));
        // The handle is gone, or now belongs to another process.
        assert_eq!(frame_window(Some(99), 7, &windows), Some(2));
        assert_eq!(frame_window(Some(3), 7, &windows), Some(2));
        assert_eq!(frame_window(None, 7, &windows), Some(2));
        assert_eq!(frame_window(None, 8, &windows), None);
    }

    #[test]
    fn only_paths_really_inside_a_folder_count() {
        assert!(is_inside_dir(r"C:\Windows\System32\cmd.exe", r"C:\Windows"));
        assert!(is_inside_dir("c:/windows/explorer.exe", r"C:\WINDOWS\"));
        assert!(!is_inside_dir(r"C:\WindowsGames\game.exe", r"C:\Windows"));
        assert!(!is_inside_dir(r"C:\Windows.old\game.exe", r"C:\Windows"));
        assert!(!is_inside_dir(r"C:\Windows", r"C:\Windows"));
        assert!(!is_inside_dir(r"D:\Games\x.exe", ""));
    }

    #[test]
    fn a_corrupt_file_is_renamed_beside_itself() {
        assert_eq!(
            quarantine_path(Path::new(
                r"C:\Users\a\AppData\Roaming\app\data\mode-state.ron"
            )),
            PathBuf::from(r"C:\Users\a\AppData\Roaming\app\data\mode-state.ron.bad")
        );
    }

    #[test]
    fn log_lines_are_json_and_the_file_rotates() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        let line = format_log_line(0, "error", "say \"hi\"\n");
        assert!(line.contains(r#""level":"error""#));
        assert!(line.contains(r#""msg":"say \"hi\"\n""#));

        let dir = std::env::temp_dir().join(format!("bgd-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("app.log");
        append_log(&path, "info", "one").unwrap();
        let mut bulky = String::new();
        bulky.push_str(&"x".repeat(LOG_MAX_BYTES as usize));
        fs::write(&path, bulky).unwrap();
        append_log(&path, "error", "two").unwrap();
        let rotated = fs::read(dir.join("app.log.1")).unwrap();
        assert!(rotated.len() as u64 >= LOG_MAX_BYTES);
        let current = fs::read_to_string(&path).unwrap();
        assert!(current.contains("two"));
        assert!(!current.contains(&"x".repeat(100)));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn covers_hide_when_their_monitor_changes_and_return_with_it() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 3440,
            bottom: 1440,
        };
        let other = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(cover_visibility(monitor, Some(monitor), true), None);
        // Unplugged: the nearest monitor is another one, or none at all.
        assert_eq!(cover_visibility(monitor, Some(other), true), Some(false));
        assert_eq!(cover_visibility(monitor, None, true), Some(false));
        assert_eq!(cover_visibility(monitor, Some(other), false), None);
        // Plugged back in at the same place and mode.
        assert_eq!(cover_visibility(monitor, Some(monitor), false), Some(true));
    }

    #[test]
    fn a_missing_saved_monitor_is_reported_but_an_unset_one_is_not() {
        let attached = ["a", "b"];
        assert!(!saved_monitor_missing(None, attached.into_iter()));
        assert!(!saved_monitor_missing(Some("b"), attached.into_iter()));
        assert!(saved_monitor_missing(Some("c"), attached.into_iter()));
        assert!(saved_monitor_missing(Some("c"), std::iter::empty()));
    }

    #[test]
    fn log_lines_stay_valid_json_with_control_characters() {
        let line = format_log_line(0, "error", "tab\there\u{1}bell\u{7f}\"q\"\\");
        assert!(line.ends_with('\n'));
        let body = line.trim_end();
        assert!(
            !body
                .chars()
                .any(|ch| u32::from(ch) < 0x20 || ch == '\u{7f}')
        );
        assert!(body.contains(r#"tab\there\u0001bell\u007f\"q\"\\"#));
    }

    #[test]
    fn worker_thread_panics_only_restore_when_the_process_aborts() {
        assert!(panic_should_restore(true, false));
        assert!(panic_should_restore(true, true));
        assert!(panic_should_restore(false, true));
        assert!(!panic_should_restore(false, false));
    }
}

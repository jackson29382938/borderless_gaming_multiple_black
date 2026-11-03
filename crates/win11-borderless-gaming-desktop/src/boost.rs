//! Boost: freezes or closes the other apps that have a window, on request.
//!
//! Frozen processes stop using CPU and disk but keep their memory, so nothing
//! is lost. Every freeze is written to a recovery file so a crash cannot leave
//! an app stuck; the next start (or the next restore) thaws them.

use std::{collections::HashSet, fs, path::Path};

use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, WPARAM},
    System::Threading::{
        GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SUSPEND_RESUME,
    },
    UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
};

use crate::{display::Bounds, game, gui, layout};

const SUSPENDED_FILE: &str = "suspended.txt";

/// Apps that stay awake: launchers, voice chat, capture, overlays and music.
const PROTECTED: [&str; 24] = [
    "battle.net.exe",
    "claude.exe",
    "discord.exe",
    "ealauncher.exe",
    "eadesktop.exe",
    "epicgameslauncher.exe",
    "galaxyclient.exe",
    "icue.exe",
    "lghub.exe",
    "medal.exe",
    "msiafterburner.exe",
    "nvcontainer.exe",
    "nvidia app.exe",
    "nvidia overlay.exe",
    "obs32.exe",
    "obs64.exe",
    "radeonsoftware.exe",
    "rtss.exe",
    "spotify.exe",
    "steam.exe",
    "steamwebhelper.exe",
    "ubisoftconnect.exe",
    "upc.exe",
    "xboxpcapp.exe",
];

// ntdll exports these but the `windows` crate does not wrap them.
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// Every other app with a window, as its process id and those windows. Skips
/// this app, protected apps and, with `only`, apps that also have a window off
/// that monitor: a process cannot be frozen or closed for one display alone.
fn others(game_exe: Option<&Path>, only: Option<Bounds>) -> Vec<(u32, Vec<HWND>)> {
    let own = unsafe { GetCurrentProcessId() };
    let windows_dir = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".to_owned())
        .to_lowercase();
    let windows = game::top_level_windows();
    let elsewhere: HashSet<u32> = only
        .map(|bounds| {
            windows
                .iter()
                .filter(|window| !layout::is_on_monitor(window.hwnd, bounds))
                .map(|window| window.pid)
                .collect()
        })
        .unwrap_or_default();

    let mut apps: Vec<(u32, Vec<HWND>)> = Vec::new();
    for window in windows {
        if window.pid == own
            || elsewhere.contains(&window.pid)
            || !game::is_app_window(window.hwnd)
            || game::window_title(window.hwnd).is_empty()
        {
            continue;
        }
        match apps.iter_mut().find(|(pid, _)| *pid == window.pid) {
            Some((_, hwnds)) => hwnds.push(window.hwnd),
            None => apps.push((window.pid, vec![window.hwnd])),
        }
    }
    apps.retain(|(pid, _)| {
        game::process_path(*pid).is_some_and(|path| !is_protected(&path, game_exe, &windows_dir))
    });
    apps
}

/// Freezes every other app with a window. Returns how many were frozen.
///
/// ponytail: one snapshot when asked; windows opened later stay awake.
/// Only the process that owns the window freezes, so a browser's helper
/// processes keep running. Add a periodic sweep if that matters.
pub(crate) fn suspend_others(
    game_exe: Option<&Path>,
    only: Option<Bounds>,
) -> Result<usize, String> {
    resume_all();
    let frozen: Vec<(u32, u64)> = others(game_exe, only)
        .into_iter()
        .filter_map(|(pid, _)| Some((pid, suspend(pid)?)))
        .collect();

    // A freeze nothing remembers could never be undone, so undo it now.
    if let Err(error) = record(&frozen) {
        resume(&frozen);
        return Err(error);
    }
    Ok(frozen.len())
}

/// The apps `close_others` would ask to close, one per program, for a picker of
/// the ones to keep open.
pub(crate) fn closable_apps(
    game_exe: Option<&Path>,
    only: Option<Bounds>,
) -> Vec<game::RunningApp> {
    let mut apps: Vec<game::RunningApp> = Vec::new();
    for (pid, hwnds) in others(game_exe, only) {
        let Some(exe) = game::process_path(pid) else {
            continue;
        };
        if !apps.iter().any(|app| game::same_path(&app.exe, &exe)) {
            apps.push(game::RunningApp {
                title: game::window_title(hwnds[0]),
                exe,
            });
        }
    }
    apps.sort_by_cached_key(|app| app.title.to_lowercase());
    apps
}

/// Asks every other app with a window, except the `keep` programs, to close, the
/// way its close button would, so an app with unsaved work still asks first.
/// Returns how many apps were asked. Frozen apps are thawed first, since a frozen
/// app cannot answer.
///
/// ponytail: a polite WM_CLOSE only; an app that hides to the tray or ignores
/// it stays open. Add a force-kill after a wait if that matters.
pub(crate) fn close_others(
    game_exe: Option<&Path>,
    only: Option<Bounds>,
    keep: &[String],
) -> usize {
    resume_all();
    let mut apps = others(game_exe, only);
    apps.retain(|(pid, _)| !game::process_path(*pid).is_some_and(|path| is_kept(&path, keep)));
    for hwnd in apps.iter().flat_map(|(_, hwnds)| hwnds) {
        let _ = unsafe { PostMessageW(Some(*hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
    apps.len()
}

/// Thaws everything this app froze, including before a crash. Idempotent.
pub(crate) fn resume_all() {
    let Some(path) = gui::recovery_file(SUSPENDED_FILE) else {
        return;
    };
    if let Ok(text) = fs::read_to_string(&path) {
        resume(&parse(&text));
    }
    let _ = fs::remove_file(path);
}

/// Whether `path` is one of the programs the user chose to keep open.
pub(crate) fn is_kept(path: &Path, keep: &[String]) -> bool {
    keep.iter()
        .any(|kept| game::same_path(Path::new(kept), path))
}

fn is_protected(path: &Path, game_exe: Option<&Path>, windows_dir: &str) -> bool {
    let full = path.to_string_lossy().to_lowercase();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    full.starts_with(windows_dir)
        || PROTECTED.contains(&name.as_str())
        || game_exe.is_some_and(|game| game::same_path(game, path))
}

fn suspend(pid: u32) -> Option<u64> {
    let process = open(pid)?;
    let stamp = creation_time(process);
    let frozen = stamp.is_some() && unsafe { NtSuspendProcess(process) } >= 0;
    let _ = unsafe { CloseHandle(process) };
    stamp.filter(|_| frozen)
}

fn resume(frozen: &[(u32, u64)]) {
    for &(pid, stamp) in frozen {
        let Some(process) = open(pid) else {
            continue;
        };
        // A reused pid belongs to some other program now; leave it alone.
        if creation_time(process) == Some(stamp) {
            let _ = unsafe { NtResumeProcess(process) };
        }
        let _ = unsafe { CloseHandle(process) };
    }
}

fn open(pid: u32) -> Option<HANDLE> {
    unsafe {
        OpenProcess(
            PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }
    .ok()
}

fn creation_time(process: HANDLE) -> Option<u64> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

fn record(frozen: &[(u32, u64)]) -> Result<(), String> {
    if frozen.is_empty() {
        return Ok(());
    }
    let path = gui::recovery_file(SUSPENDED_FILE)
        .ok_or_else(|| "The recovery folder is unavailable.".to_owned())?;
    fs::write(path, format(frozen))
        .map_err(|error| format!("Could not save the recovery list: {error}"))
}

fn format(frozen: &[(u32, u64)]) -> String {
    frozen
        .iter()
        .map(|(pid, stamp)| format!("{pid} {stamp}\n"))
        .collect()
}

fn parse(text: &str) -> Vec<(u32, u64)> {
    text.lines()
        .filter_map(|line| {
            let (pid, stamp) = line.split_once(' ')?;
            Some((pid.parse().ok()?, stamp.parse().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_list_round_trips_and_system_apps_are_protected() {
        let frozen = vec![(4_u32, 133_000_000_000_000_000_u64), (812, 7)];
        assert_eq!(parse(&format(&frozen)), frozen);
        assert!(parse("garbage\n12\n").is_empty());

        let windows = r"c:\windows";
        let check = |path: &str, game: Option<&str>| {
            is_protected(Path::new(path), game.map(Path::new), windows)
        };
        assert!(check(r"C:\Windows\System32\taskmgr.exe", None));
        assert!(check(r"C:\Program Files\Discord\Discord.exe", None));
        assert!(check(
            r"D:\Games\Elden\game.exe",
            Some(r"d:/games/elden/GAME.exe")
        ));
        assert!(!check(r"C:\Program Files\Notepad++\notepad++.exe", None));
    }

    #[test]
    fn kept_apps_match_by_path_regardless_of_case_and_slashes() {
        let keep = vec![r"C:\Program Files\Notepad++\notepad++.exe".to_owned()];
        assert!(is_kept(
            Path::new("c:/program files/notepad++/NOTEPAD++.exe"),
            &keep
        ));
        assert!(!is_kept(Path::new(r"C:\Windows\notepad.exe"), &keep));
        assert!(!is_kept(Path::new(r"C:\x\a.exe"), &[]));
    }
}

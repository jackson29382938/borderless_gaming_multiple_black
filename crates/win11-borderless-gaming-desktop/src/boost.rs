//! Boost: freezes the other apps that have a window while Gaming Mode is on.
//!
//! Frozen processes stop using CPU and disk but keep their memory, so nothing
//! is lost. Every freeze is written to a recovery file so a crash cannot leave
//! an app stuck; the next start (or the next restore) thaws them.

use std::{collections::HashSet, fs, path::Path};

use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE},
    System::Threading::{
        GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SUSPEND_RESUME,
    },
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

/// Freezes every other app with a window. Returns how many were frozen.
/// With `only`, apps that also have a window off that monitor stay awake: a
/// process cannot be frozen for one display alone.
///
/// ponytail: one snapshot at activation; windows opened later stay awake.
/// Only the process that owns the window freezes, so a browser's helper
/// processes keep running. Add a periodic sweep if that matters.
pub(crate) fn suspend_others(
    game_exe: Option<&Path>,
    only: Option<Bounds>,
) -> Result<usize, String> {
    resume_all();
    let own = unsafe { GetCurrentProcessId() };
    let windows_dir = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".to_owned())
        .to_lowercase();
    let mut seen = HashSet::new();
    let mut frozen = Vec::new();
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

    for window in windows {
        if window.pid == own
            || elsewhere.contains(&window.pid)
            || !game::is_app_window(window.hwnd)
            || game::window_title(window.hwnd).is_empty()
            || !seen.insert(window.pid)
        {
            continue;
        }
        let Some(path) = game::process_path(window.pid) else {
            continue;
        };
        if is_protected(&path, game_exe, &windows_dir) {
            continue;
        }
        if let Some(stamp) = suspend(window.pid) {
            frozen.push((window.pid, stamp));
        }
    }

    // A freeze nothing remembers could never be undone, so undo it now.
    if let Err(error) = record(&frozen) {
        resume(&frozen);
        return Err(error);
    }
    Ok(frozen.len())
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
}

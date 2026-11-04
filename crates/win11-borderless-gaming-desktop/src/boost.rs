//! Boost: freezes or closes the other apps that have a window, on request, and
//! freezes the windowless background programs that compete with a game.
//!
//! Frozen processes stop using CPU and disk but keep their memory, so nothing
//! is lost. Every freeze is written to a recovery file so a crash cannot leave
//! an app stuck; the next start (or the next restore) thaws them.

use std::{
    collections::HashSet,
    fs,
    mem::size_of,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, WPARAM},
    System::{
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{
            GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SET_QUOTA, PROCESS_SUSPEND_RESUME, SetProcessWorkingSetSize,
        },
    },
    UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
};

use crate::{display::Bounds, game, gui, layout};

const SUSPENDED_FILE: &str = "suspended.txt";

/// How long Quit waits for apps to go, and how often it looks.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
const CLOSE_POLL: Duration = Duration::from_millis(300);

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

/// Programs that work without a window and compete with a game for the disk,
/// network and processor: cloud sync, creative-suite helpers, animated wallpapers
/// and Phone Link. Frozen with the other apps; they pick up where they left off.
/// Curated, not measured: add the names of any that bother you.
const BACKGROUND: &[&str] = &[
    "adobecollabsync.exe",
    "adobeipcbroker.exe",
    "adobe desktop service.exe",
    "cclibrary.exe",
    "ccxprocess.exe",
    "coresync.exe",
    "creative cloud.exe",
    "dropbox.exe",
    "googledrivefs.exe",
    "googleupdate.exe",
    "iclouddrive.exe",
    "icloudservices.exe",
    "megasync.exe",
    "microsoftedgeupdate.exe",
    "nextcloud.exe",
    "onedrive.exe",
    "phoneexperiencehost.exe",
    "rainmeter.exe",
    "syncthing.exe",
    "wallpaper32.exe",
    "wallpaper64.exe",
    "yourphone.exe",
];

// ntdll exports these but the `windows` crate does not wrap them.
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// How an app's windows are reached, which also decides what protects it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    /// An app that owns its windows.
    Plain,
    /// A File Explorer window: the shell's own process, but each window is a folder.
    Folder,
    /// A Store app drawn inside an ApplicationFrameHost window.
    Hosted,
}

fn kind_of(class: &str) -> Kind {
    match class {
        "CabinetWClass" | "ExploreWClass" => Kind::Folder,
        "ApplicationFrameWindow" => Kind::Hosted,
        _ => Kind::Plain,
    }
}

/// One program with windows on screen, and those windows.
struct Target {
    pid: u32,
    exe: PathBuf,
    title: String,
    hwnds: Vec<HWND>,
}

/// Every other app with a window. Skips this app, protected apps and, with
/// `only`, apps that also have a window off that monitor: a process cannot be
/// frozen or closed for one display alone.
///
/// `closing` also finds the windows the shell hides (another virtual desktop, a
/// suspended Store app) and the ones Windows draws for others: File Explorer
/// folders and Store apps, which a freeze must not touch.
fn targets(game_exe: Option<&Path>, only: Option<Bounds>, closing: bool) -> Vec<Target> {
    let own = unsafe { GetCurrentProcessId() };
    let windows_dir = windows_dir();
    let windows = if closing {
        game::all_top_level_windows()
    } else {
        game::top_level_windows()
    };

    let mut found: Vec<(u32, Kind, HWND)> = Vec::new();
    for window in windows {
        if window.pid == own
            || !game::is_app_window(window.hwnd)
            || game::window_title(window.hwnd).is_empty()
        {
            continue;
        }
        let class = if closing {
            game::window_class(window.hwnd)
        } else {
            String::new()
        };
        // A Store app's inner window is closed through its frame.
        if class == game::CORE_WINDOW {
            continue;
        }
        let kind = kind_of(&class);
        let pid = match kind {
            Kind::Hosted => game::hosted_pid(window.hwnd).unwrap_or(window.pid),
            _ => window.pid,
        };
        found.push((pid, kind, window.hwnd));
    }

    // A folder or Store window is judged alone; any other app by all its windows.
    let off = |hwnd| only.is_some_and(|bounds| !layout::is_on_monitor(hwnd, bounds));
    let elsewhere: HashSet<u32> = found
        .iter()
        .filter(|&&(_, kind, hwnd)| kind == Kind::Plain && off(hwnd))
        .map(|&(pid, ..)| pid)
        .collect();
    found.retain(|&(pid, kind, hwnd)| match kind {
        Kind::Plain => !elsewhere.contains(&pid),
        _ => !off(hwnd),
    });

    let mut apps: Vec<(u32, Kind, Vec<HWND>)> = Vec::new();
    for (pid, kind, hwnd) in found {
        match apps.iter_mut().find(|(known, ..)| *known == pid) {
            Some((.., hwnds)) => hwnds.push(hwnd),
            None => apps.push((pid, kind, vec![hwnd])),
        }
    }
    apps.into_iter()
        .filter_map(|(pid, kind, hwnds)| {
            let exe = game::process_path(pid)?;
            (!is_protected(&exe, game_exe, &windows_dir, kind)).then(|| Target {
                pid,
                title: game::window_title(hwnds[0]),
                exe,
                hwnds,
            })
        })
        .collect()
}

fn windows_dir() -> String {
    std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".to_owned())
        .to_lowercase()
}

/// The `BACKGROUND` programs that are running, unprotected, and have no window on
/// a monitor `only` leaves alone (`elsewhere` holds those windowed apps' pids).
fn background(game_exe: Option<&Path>, elsewhere: &HashSet<u32>) -> Vec<u32> {
    let own = unsafe { GetCurrentProcessId() };
    let windows_dir = windows_dir();
    game::processes()
        .into_iter()
        .filter(|(pid, _, name)| {
            *pid != own && BACKGROUND.contains(&name.as_str()) && !elsewhere.contains(pid)
        })
        .filter(|&(pid, ..)| {
            game::process_path(pid)
                .is_some_and(|path| !is_protected(&path, game_exe, &windows_dir, Kind::Plain))
        })
        .map(|(pid, ..)| pid)
        .collect()
}

/// Freezes every other app with a window, plus the windowless `BACKGROUND`
/// programs. Returns how many were frozen.
///
/// ponytail: one snapshot when asked; windows opened later stay awake.
/// Only the process that owns the window freezes, so a browser's helper
/// processes keep running. Add a periodic sweep if that matters.
pub(crate) fn suspend_others(
    game_exe: Option<&Path>,
    only: Option<Bounds>,
) -> Result<usize, String> {
    resume_all();
    let mut pids: Vec<u32> = targets(game_exe, only, false)
        .into_iter()
        .map(|app| app.pid)
        .collect();
    // A background program with a window on another monitor is left alone, like
    // any other app there.
    let elsewhere: HashSet<u32> = if only.is_some() {
        targets(game_exe, None, false)
            .into_iter()
            .map(|app| app.pid)
            .collect()
    } else {
        HashSet::new()
    };
    for pid in background(game_exe, &elsewhere) {
        if !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    let frozen: Vec<(u32, u64)> = pids
        .into_iter()
        .filter_map(|pid| Some((pid, suspend(pid)?)))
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
    for app in targets(game_exe, only, true) {
        if !apps
            .iter()
            .any(|known| game::same_path(&known.exe, &app.exe))
        {
            apps.push(game::RunningApp {
                title: app.title,
                exe: app.exe,
            });
        }
    }
    apps.sort_by_cached_key(|app| app.title.to_lowercase());
    apps
}

/// What a Quit did: how many apps it asked, the titles still open once it
/// stopped waiting, and every app still open for the keep list.
pub(crate) struct QuitReport {
    pub(crate) asked: usize,
    pub(crate) left: Vec<String>,
    pub(crate) open: Vec<game::RunningApp>,
}

/// Asks every other app with a window, except the `keep` programs, to close, the
/// way its close button would, so an app with unsaved work still asks first.
/// Then waits a few seconds for them to go, so run it off the UI thread. Frozen
/// apps are thawed first, since a frozen app cannot answer.
///
/// ponytail: a polite WM_CLOSE only, so an app that asks to save or hides in the
/// tray stays open and is reported as left. Add a force-kill if that matters.
pub(crate) fn close_others(
    game_exe: Option<&Path>,
    only: Option<Bounds>,
    keep: &[String],
) -> QuitReport {
    resume_all();
    let asked = targets(game_exe, only, true)
        .into_iter()
        .filter(|app| !is_kept(&app.exe, keep))
        .inspect(|app| {
            for hwnd in &app.hwnds {
                let _ = unsafe { PostMessageW(Some(*hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        })
        .count();

    let deadline = Instant::now() + CLOSE_WAIT;
    loop {
        let open = closable_apps(game_exe, only);
        let left: Vec<String> = open
            .iter()
            .filter(|app| !is_kept(&app.exe, keep))
            .map(|app| app.title.clone())
            .collect();
        if left.is_empty() || Instant::now() >= deadline {
            return QuitReport { asked, left, open };
        }
        thread::sleep(CLOSE_POLL);
    }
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

/// What a memory trim did: how many processes were trimmed, and the memory
/// Windows could give a program at once (free pages plus the ones it can take
/// back from others), before and after, in bytes.
pub(crate) struct MemoryReport {
    pub(crate) trimmed: usize,
    pub(crate) before: u64,
    pub(crate) after: u64,
}

/// Asks Windows to take the idle memory back from every other program, so the
/// game gets it without waiting. Nothing is closed or lost: the pages go to the
/// standby list or the page file, and a program fetches back what it still uses.
/// Launchers, voice chat, overlays, Windows itself and the game are left alone.
///
/// ponytail: the standby list itself is not purged; that needs administrator
/// rights and can slow the game's own loading. It runs on the calling thread, a
/// fraction of a second for a typical desktop.
pub(crate) fn free_memory(game_exe: Option<&Path>) -> MemoryReport {
    let before = available_memory();
    let own = unsafe { GetCurrentProcessId() };
    let windows_dir = windows_dir();
    let trimmed = game::processes()
        .into_iter()
        .filter(|&(pid, ..)| pid != own)
        .filter(|&(pid, ..)| {
            game::process_path(pid)
                .is_some_and(|path| !is_protected(&path, game_exe, &windows_dir, Kind::Plain))
        })
        .filter(|&(pid, ..)| trim(pid))
        .count();
    MemoryReport {
        trimmed,
        before,
        after: available_memory(),
    }
}

fn trim(pid: u32) -> bool {
    let Ok(process) = (unsafe {
        OpenProcess(
            PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }) else {
        return false;
    };
    // (SIZE_T)-1 for both limits removes as many pages as possible.
    let trimmed = unsafe { SetProcessWorkingSetSize(process, usize::MAX, usize::MAX) }.is_ok();
    let _ = unsafe { CloseHandle(process) };
    trimmed
}

fn available_memory() -> u64 {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut status) }.map_or(0, |()| status.ullAvailPhys)
}

/// Whether `path` is one of the programs the user chose to keep open.
pub(crate) fn is_kept(path: &Path, keep: &[String]) -> bool {
    keep.iter()
        .any(|kept| game::same_path(Path::new(kept), path))
}

/// Windows programs are spared except the ones whose windows are the user's own
/// to close: File Explorer folders and Store apps such as Settings.
fn is_protected(path: &Path, game_exe: Option<&Path>, windows_dir: &str, kind: Kind) -> bool {
    let full = path.to_string_lossy().to_lowercase();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    (kind == Kind::Plain && full.starts_with(windows_dir))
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
            is_protected(Path::new(path), game.map(Path::new), windows, Kind::Plain)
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
    fn background_programs_are_lowercase_and_never_protected() {
        assert!(BACKGROUND.iter().all(|name| {
            *name == name.to_lowercase() && name.ends_with(".exe") && !PROTECTED.contains(name)
        }));
        // Nothing running here is both a background program and the protected game.
        let elsewhere = HashSet::new();
        let own = std::env::current_exe().unwrap();
        assert!(!background(Some(&own), &elsewhere).contains(&std::process::id()));
    }

    #[test]
    fn a_working_set_can_be_trimmed_and_memory_is_measured() {
        // Only this test process: the real thing trims everyone else's.
        assert!(trim(std::process::id()));
        assert!(available_memory() > 0);
    }

    #[test]
    fn folders_and_store_apps_are_closable_but_launchers_stay_protected() {
        let windows = r"c:\windows";
        let protected = |path: &str, kind| is_protected(Path::new(path), None, windows, kind);
        assert!(protected(r"C:\Windows\explorer.exe", Kind::Plain));
        assert!(!protected(r"C:\Windows\explorer.exe", Kind::Folder));
        assert!(!protected(
            r"C:\Windows\ImmersiveControlPanel\SystemSettings.exe",
            Kind::Hosted
        ));
        assert!(protected(
            r"C:\Program Files\WindowsApps\x\XboxPcApp.exe",
            Kind::Hosted
        ));

        assert_eq!(kind_of("CabinetWClass"), Kind::Folder);
        assert_eq!(kind_of("ApplicationFrameWindow"), Kind::Hosted);
        assert_eq!(kind_of("Chrome_WidgetWin_1"), Kind::Plain);
        // The desktop itself is explorer.exe too, but not a folder window.
        assert_eq!(kind_of("Progman"), Kind::Plain);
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

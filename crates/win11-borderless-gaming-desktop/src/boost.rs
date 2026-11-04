//! Boost: freezes or closes the other apps that have a window, on request, and
//! freezes the windowless background programs that compete with a game.
//!
//! Frozen processes stop using CPU and disk but keep their memory, so nothing
//! is lost. Every freeze is written to a recovery file so a crash cannot leave
//! an app stuck; the next start (or the next restore) thaws them.

use std::{
    collections::{HashMap, HashSet},
    fs,
    mem::size_of,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME, HANDLE, HWND, LPARAM, WPARAM},
        System::{
            Performance::{
                PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
                PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
                PdhGetFormattedCounterArrayW, PdhOpenQueryW,
            },
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW},
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::{
                GetCurrentProcessId, GetProcessTimes, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SUSPEND_RESUME,
                PROCESS_TERMINATE, SetProcessWorkingSetSize, TerminateProcess,
            },
        },
        UI::{
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
                SendInput, VIRTUAL_KEY, VK_F4, VK_LCONTROL, VK_LWIN,
            },
            WindowsAndMessaging::{PostMessageW, WM_CLOSE},
        },
    },
    core::{PCWSTR, w},
};

use crate::{display::Bounds, game, gui, layout};

const SUSPENDED_FILE: &str = "suspended.txt";

/// How long Quit waits for apps to go, how often it looks, and when it starts
/// force-closing the programs on the user's list.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
const CLOSE_POLL: Duration = Duration::from_millis(300);
const FORCE_AFTER: Duration = Duration::from_secs(2);

/// A program using more than this share of the graphics card is a game, whatever
/// its exe is called. Two readings this far apart make one measurement.
const GPU_BUSY: f64 = 20.0;
const GPU_SAMPLE: Duration = Duration::from_millis(300);

/// Apps that stay awake: launchers, voice chat, capture, overlays and music.
const PROTECTED: [&str; 25] = [
    "battle.net.exe",
    "borderless gaming tool.exe",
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

/// The game that Freeze, Quit and Free up memory must never touch: the selected
/// program and the game Gaming Mode is following.
#[derive(Clone, Default)]
pub(crate) struct Game {
    pub(crate) exe: Option<PathBuf>,
    pub(crate) pid: Option<u32>,
}

impl Game {
    /// Every process to leave alone, found by what it is, not only by its name:
    /// the profile's exe is often a launcher stub, and the game itself is another
    /// exe in the same install folder (or one it starts). So this is the game, any
    /// program running from its folder, everything those start and, with `gpu`,
    /// whatever is working the graphics card hard (about a third of a second).
    ///
    /// ponytail: children are found by parent pid, which Windows can reuse; the
    /// worst case is sparing a program that should have been closed.
    fn spared(&self, gpu: bool) -> HashSet<u32> {
        let processes = game::processes();
        let folder = self
            .exe
            .as_deref()
            .and_then(Path::parent)
            // Never a whole drive: a game exe sitting in a root would spare everything.
            .filter(|folder| folder.parent().is_some());
        let mut roots: HashSet<u32> = self.pid.into_iter().collect();
        if let Some(exe) = self.exe.as_deref() {
            roots.extend(processes.iter().map(|&(pid, ..)| pid).filter(|&pid| {
                game::process_path(pid).is_some_and(|path| {
                    game::same_path(&path, exe)
                        || folder.is_some_and(|folder| in_folder(&path, folder))
                })
            }));
        }
        let mut spared = with_children(roots, &processes);
        if gpu {
            spared.extend(gpu_busy(&gpu_samples()));
        }
        spared
    }
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// Whether `path` is somewhere under `folder`.
fn in_folder(path: &Path, folder: &Path) -> bool {
    let mut prefix = lower(folder);
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    lower(path).starts_with(&prefix)
}

/// `family` plus every process started by one of its members, however deep.
fn with_children(mut family: HashSet<u32>, processes: &[(u32, u32, String)]) -> HashSet<u32> {
    while processes
        .iter()
        .any(|&(pid, parent, _)| family.contains(&parent) && family.insert(pid))
    {}
    family
}

/// The pid in a graphics-card counter instance such as
/// `pid_1234_luid_0x00000000_0x0000AB12_phys_0_eng_0_engtype_3D`.
fn gpu_pid(instance: &str) -> Option<u32> {
    instance
        .strip_prefix("pid_")?
        .split('_')
        .next()?
        .parse()
        .ok()
}

/// The programs whose graphics-card engines add up to more than `GPU_BUSY` percent.
fn gpu_busy(samples: &[(String, f64)]) -> HashSet<u32> {
    let mut load: HashMap<u32, f64> = HashMap::new();
    for (instance, percent) in samples {
        if let Some(pid) = gpu_pid(instance) {
            *load.entry(pid).or_default() += percent;
        }
    }
    load.into_iter()
        .filter(|&(_, percent)| percent > GPU_BUSY)
        .map(|(pid, _)| pid)
        .collect()
}

/// Every graphics-card engine's busy percentage right now, by counter instance.
/// Empty when Windows has no such counter.
fn gpu_samples() -> Vec<(String, f64)> {
    let (mut query, mut counter) = (PDH_HQUERY::default(), PDH_HCOUNTER::default());
    let mut samples = Vec::new();
    if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
        return samples;
    }
    // A rate needs two readings: the first only sets the baseline.
    let ready = unsafe {
        PdhAddEnglishCounterW(
            query,
            w!(r"\GPU Engine(*)\Utilization Percentage"),
            0,
            &mut counter,
        )
    } == 0
        && unsafe { PdhCollectQueryData(query) } == 0;
    if ready {
        thread::sleep(GPU_SAMPLE);
        if unsafe { PdhCollectQueryData(query) } == 0 {
            samples = counter_values(counter);
        }
    }
    unsafe { PdhCloseQuery(query) };
    samples
}

fn counter_values(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
    let (mut bytes, mut count) = (0_u32, 0_u32);
    // The first call only says how big the answer is.
    let size = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None)
    };
    if size != PDH_MORE_DATA {
        return Vec::new();
    }
    // u64 units keep the buffer aligned for the structs placed in it.
    let mut buffer = vec![0_u64; (bytes as usize).div_ceil(size_of::<u64>())];
    let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    let read = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(items))
    };
    if read != 0 {
        return Vec::new();
    }
    (0..count as usize)
        .map(|index| unsafe { &*items.add(index) })
        // 0 and 1 are "valid data" and "new data"; anything else is not a reading.
        .filter(|item| item.FmtValue.CStatus <= 1)
        .map(|item| {
            (
                unsafe { item.szName.to_string() }.unwrap_or_default(),
                unsafe { item.FmtValue.Anonymous.doubleValue },
            )
        })
        .collect()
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

/// Every other app with a window. Skips this app, protected apps, the `spared`
/// game and, with `only`, apps that also have a window off that monitor: a
/// process cannot be frozen or closed for one display alone.
///
/// `closing` also finds the windows the shell hides (another virtual desktop, a
/// suspended Store app) and the ones Windows draws for others: File Explorer
/// folders and Store apps, which a freeze must not touch.
fn targets(spared: &HashSet<u32>, only: Option<Bounds>, closing: bool) -> Vec<Target> {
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
            (!is_protected(pid, &exe, spared, &windows_dir, kind)).then(|| Target {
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
fn background(spared: &HashSet<u32>, elsewhere: &HashSet<u32>) -> Vec<u32> {
    let own = unsafe { GetCurrentProcessId() };
    let windows_dir = windows_dir();
    game::processes()
        .into_iter()
        .filter(|(pid, _, name)| {
            *pid != own && BACKGROUND.contains(&name.as_str()) && !elsewhere.contains(pid)
        })
        .filter(|&(pid, ..)| {
            game::process_path(pid)
                .is_some_and(|path| !is_protected(pid, &path, spared, &windows_dir, Kind::Plain))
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
pub(crate) fn suspend_others(game: &Game, only: Option<Bounds>) -> Result<usize, String> {
    resume_all();
    let spared = game.spared(true);
    let mut pids: Vec<u32> = targets(&spared, only, false)
        .into_iter()
        .map(|app| app.pid)
        .collect();
    // A background program with a window on another monitor is left alone, like
    // any other app there.
    let elsewhere: HashSet<u32> = if only.is_some() {
        targets(&spared, None, false)
            .into_iter()
            .map(|app| app.pid)
            .collect()
    } else {
        HashSet::new()
    };
    for pid in background(&spared, &elsewhere) {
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
/// the ones to keep open. Quick enough for the UI thread: it does not look at the
/// graphics card, so a busy app may be listed that Quit would then spare.
pub(crate) fn closable_apps(game: &Game, only: Option<Bounds>) -> Vec<game::RunningApp> {
    closable(&game.spared(false), only)
}

fn closable(spared: &HashSet<u32>, only: Option<Bounds>) -> Vec<game::RunningApp> {
    let mut apps: Vec<game::RunningApp> = Vec::new();
    for app in targets(spared, only, true) {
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
/// stopped waiting, every app still open for the keep list, how many programs it
/// had to force-close and how many extra virtual desktops it closed.
pub(crate) struct QuitReport {
    pub(crate) asked: usize,
    pub(crate) left: Vec<String>,
    pub(crate) open: Vec<game::RunningApp>,
    pub(crate) forced: usize,
    pub(crate) desktops: usize,
}

/// Asks every other app with a window, except the `keep` programs, to close, the
/// way its close button would, so an app with unsaved work still asks first.
/// Then waits a few seconds for them to go, so run it off the UI thread. Frozen
/// apps are thawed first, since a frozen app cannot answer.
///
/// Programs named in `force` (comma-separated) that are still running after
/// `FORCE_AFTER` are ended outright: tray apps and the like that ignore a polite
/// close. Without `only`, the extra virtual desktops are closed at the end, which
/// moves any window left on them to the one that remains.
///
/// ponytail: any other app that asks to save or hides in the tray stays open and
/// is reported as left; only the `force` list is ended outright.
pub(crate) fn close_others(
    game: &Game,
    only: Option<Bounds>,
    keep: &[String],
    force: &str,
) -> QuitReport {
    resume_all();
    let spared = game.spared(true);
    let asked = targets(&spared, only, true)
        .into_iter()
        .filter(|app| !is_kept(&app.exe, keep))
        .inspect(|app| {
            for hwnd in &app.hwnds {
                let _ = unsafe { PostMessageW(Some(*hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        })
        .count();

    let names = force_names(force);
    let mut forced: HashSet<u32> = HashSet::new();
    let started = Instant::now();
    let (open, left) = loop {
        let open = closable(&spared, only);
        let left: Vec<String> = open
            .iter()
            .filter(|app| !is_kept(&app.exe, keep))
            .map(|app| app.title.clone())
            .collect();
        let stuck = force_targets(&spared, keep, &names);
        let waited = started.elapsed();
        if (left.is_empty() && stuck.is_empty()) || waited >= CLOSE_WAIT {
            break (open, left);
        }
        if waited >= FORCE_AFTER {
            forced.extend(stuck.into_iter().filter(|&pid| terminate(pid)));
        }
        thread::sleep(CLOSE_POLL);
    };
    let desktops = if only.is_none() {
        close_extra_desktops()
    } else {
        0
    };
    QuitReport {
        asked,
        left,
        open,
        forced: forced.len(),
        desktops,
    }
}

/// Program names from a comma-separated list, as process names: trimmed,
/// lowercase, with ".exe" added when left off.
fn force_names(list: &str) -> Vec<String> {
    list.split(',')
        .map(|name| name.trim().to_lowercase())
        .filter(|name| !name.is_empty())
        .map(|name| {
            if name.ends_with(".exe") {
                name
            } else {
                format!("{name}.exe")
            }
        })
        .collect()
}

/// The running programs named in `names` that may be ended: not this app, not the
/// game, not a launcher or overlay, and not one the user chose to keep open.
fn force_targets(spared: &HashSet<u32>, keep: &[String], names: &[String]) -> Vec<u32> {
    let own = unsafe { GetCurrentProcessId() };
    game::processes()
        .into_iter()
        .filter(|(pid, _, name)| {
            *pid != own
                && !spared.contains(pid)
                && names.contains(name)
                && !PROTECTED.contains(&name.as_str())
        })
        .filter(|&(pid, ..)| !game::process_path(pid).is_some_and(|path| is_kept(&path, keep)))
        .map(|(pid, ..)| pid)
        .collect()
}

fn terminate(pid: u32) -> bool {
    let Ok(process) = (unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }) else {
        return false;
    };
    let ended = unsafe { TerminateProcess(process, 1) }.is_ok();
    let _ = unsafe { CloseHandle(process) };
    ended
}

/// How many virtual desktops exist, from the list of ids Windows keeps (16 bytes
/// each). One when the list is missing, as it is until a second desktop is made.
fn desktop_count() -> usize {
    let mut bytes = 0_u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops"),
            w!("VirtualDesktopIDs"),
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status == ERROR_SUCCESS {
        (bytes as usize / 16).max(1)
    } else {
        1
    }
}

/// Closes every virtual desktop but one, the way Ctrl+Win+F4 does it: each press
/// closes the current desktop and moves its windows to the next. Returns how many
/// went. The keys go to the foreground window, which is this app's.
fn close_extra_desktops() -> usize {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    };
    let shortcut = [
        key(VK_LCONTROL, false),
        key(VK_LWIN, false),
        key(VK_F4, false),
        key(VK_F4, true),
        key(VK_LWIN, true),
        key(VK_LCONTROL, true),
    ];
    let start = desktop_count();
    for _ in 1..start {
        unsafe { SendInput(&shortcut, size_of::<INPUT>() as i32) };
        thread::sleep(CLOSE_POLL);
    }
    start.saturating_sub(desktop_count())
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
pub(crate) fn free_memory(game: &Game) -> MemoryReport {
    let before = available_memory();
    let own = unsafe { GetCurrentProcessId() };
    let windows_dir = windows_dir();
    let spared = game.spared(true);
    let trimmed = game::processes()
        .into_iter()
        .filter(|&(pid, ..)| pid != own)
        .filter(|&(pid, ..)| {
            game::process_path(pid)
                .is_some_and(|path| !is_protected(pid, &path, &spared, &windows_dir, Kind::Plain))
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

/// Whether a program stays as it is: the game (`spared`), the launchers and
/// overlays, and Windows programs, except the ones whose windows are the user's
/// own to close: File Explorer folders and Store apps such as Settings.
fn is_protected(
    pid: u32,
    path: &Path,
    spared: &HashSet<u32>,
    windows_dir: &str,
    kind: Kind,
) -> bool {
    let full = path.to_string_lossy().to_lowercase();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    spared.contains(&pid)
        || (kind == Kind::Plain && full.starts_with(windows_dir))
        || PROTECTED.contains(&name.as_str())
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
        let spared = HashSet::from([77_u32]);
        let check = |pid: u32, path: &str| {
            is_protected(pid, Path::new(path), &spared, windows, Kind::Plain)
        };
        assert!(check(1, r"C:\Windows\System32\taskmgr.exe"));
        assert!(check(1, r"C:\Program Files\Discord\Discord.exe"));
        // The game is spared by pid, whatever its exe is called.
        assert!(check(77, r"D:\Games\Elden\game-shipping.exe"));
        assert!(!check(78, r"D:\Games\Elden\game-shipping.exe"));
        assert!(!check(1, r"C:\Program Files\Notepad++\notepad++.exe"));
    }

    #[test]
    fn background_programs_are_lowercase_and_never_protected() {
        assert!(BACKGROUND.iter().all(|name| {
            *name == name.to_lowercase() && name.ends_with(".exe") && !PROTECTED.contains(name)
        }));
        // Nothing running here is both a background program and this process.
        let own = HashSet::from([std::process::id()]);
        assert!(!background(&own, &HashSet::new()).contains(&std::process::id()));
    }

    #[test]
    fn a_game_is_found_by_folder_and_children_not_only_by_exe() {
        let folder = Path::new(r"D:\MXGP 26 - SteamGG.NET\MXGP 26 - SteamGG.NET");
        assert!(in_folder(
            Path::new(
                r"d:/mxgp 26 - steamgg.net/MXGP 26 - SteamGG.NET/MXGP26/Binaries/Win64/MXGP26-Win64-Shipping.exe"
            ),
            folder
        ));
        // A sibling that merely starts with the same letters is not inside it.
        assert!(!in_folder(
            Path::new(r"D:\MXGP 26 - SteamGG.NET\MXGP 26 - SteamGG.NET2\x.exe"),
            folder
        ));
        assert!(!in_folder(Path::new(r"C:\Windows\notepad.exe"), folder));

        let processes: Vec<(u32, u32, String)> = vec![
            (10, 1, "launcher.exe".into()),
            (11, 10, "game.exe".into()),
            (12, 11, "crashreporter.exe".into()),
            (20, 1, "chrome.exe".into()),
        ];
        let family = with_children(HashSet::from([10]), &processes);
        assert_eq!(family, HashSet::from([10, 11, 12]));
        assert!(with_children(HashSet::new(), &processes).is_empty());
    }

    #[test]
    fn a_game_in_a_drive_root_does_not_spare_the_whole_drive() {
        let game = Game {
            exe: Some(PathBuf::from(r"D:\game.exe")),
            pid: None,
        };
        // Only this process could match the exe, and none here is D:\game.exe.
        assert!(game.spared(false).is_empty());
    }

    #[test]
    fn busy_graphics_programs_are_found_from_counter_names() {
        assert_eq!(
            gpu_pid("pid_1234_luid_0x00000000_0x0000AB12_phys_0_eng_0_engtype_3D"),
            Some(1234)
        );
        assert_eq!(gpu_pid("luid_0x1"), None);

        let sample = |pid: u32, engine: u32, percent: f64| {
            (
                format!("pid_{pid}_luid_0x0_0x1_phys_0_eng_{engine}_engtype_3D"),
                percent,
            )
        };
        // 10 + 15 across two engines passes the threshold; 19.9 alone does not.
        let busy = gpu_busy(&[
            sample(1, 0, 10.0),
            sample(1, 1, 15.0),
            sample(2, 0, 19.9),
            sample(3, 0, 80.0),
        ]);
        assert_eq!(busy, HashSet::from([1, 3]));
    }

    #[test]
    fn the_graphics_counter_can_be_read_on_this_machine() {
        // Empty on a machine with no graphics counters; otherwise every name has a pid.
        let samples = gpu_samples();
        eprintln!("{} graphics engine readings", samples.len());
        assert!(samples.iter().all(|(name, _)| gpu_pid(name).is_some()));
    }

    #[test]
    fn force_close_lists_become_process_names() {
        assert_eq!(
            force_names(" PulseSecure , Grok Bot.exe,, taskmgr.EXE "),
            ["pulsesecure.exe", "grok bot.exe", "taskmgr.exe"]
        );
        assert!(force_names("  ,").is_empty());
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
        let spared = HashSet::new();
        let protected = |path: &str, kind| is_protected(1, Path::new(path), &spared, windows, kind);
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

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
        Foundation::{HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM},
        Security::{
            EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenSessionId, TokenUser,
        },
        System::{
            Performance::{
                PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
                PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
                PdhGetFormattedCounterArrayW, PdhOpenQueryW,
            },
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::{
                GetCurrentProcess, GetCurrentProcessId, IsProcessCritical, OpenProcess,
                OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
                PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
                SetProcessWorkingSetSize, TerminateProcess, WaitForSingleObject,
            },
        },
        UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
        },
    },
    core::{BOOL, Owned, PCWSTR, w},
};

use crate::{
    display::Bounds,
    game::{self, ProcessIdentity, Session},
    gui, layout,
};

const SUSPENDED_FILE: &str = "suspended.txt";

/// How long Quit waits for a polite close before it ends what is left by force,
/// and how long it then waits (in milliseconds) for Windows to finish each one.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
const CLOSE_POLL: Duration = Duration::from_millis(300);
const FORCE_WAIT_MS: u32 = 2000;

/// GPU use is a picker hint. It never authorizes cleanup or identifies a game.
const GPU_BUSY: f64 = 20.0;
const GPU_SAMPLE: Duration = Duration::from_millis(300);

/// Recognizable tray apps that can remain running without a closeable window.
const TRAY_APPS: &[&str] = &[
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

/// GPU use and foreground ownership rank suggestions. The user chooses the game.
pub(crate) fn game_suggestions() -> Vec<game::RunningApp> {
    let mut foreground = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut foreground)) };
    let busy = gpu_busy(&gpu_samples());
    let mut apps = game::running_apps();
    apps.sort_by_key(|app| {
        let pids = game::copies(&app.exe);
        (
            !pids.iter().any(|(pid, _)| busy.contains(pid)),
            !pids.iter().any(|(pid, _)| *pid == foreground),
        )
    });
    apps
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

/// Each program's graphics-card engines added up, as a percentage by pid.
pub(crate) fn gpu_load(samples: &[(String, f64)]) -> HashMap<u32, f64> {
    let mut load: HashMap<u32, f64> = HashMap::new();
    for (instance, percent) in samples {
        if let Some(pid) = gpu_pid(instance) {
            *load.entry(pid).or_default() += percent;
        }
    }
    load
}

/// The programs whose graphics-card engines add up to more than `GPU_BUSY` percent.
fn gpu_busy(samples: &[(String, f64)]) -> HashSet<u32> {
    gpu_load(samples)
        .into_iter()
        .filter(|&(_, percent)| percent > GPU_BUSY)
        .map(|(pid, _)| pid)
        .collect()
}

/// The graphics-card counter, kept open so each `read` covers the time since the
/// one before (the first `read` covers the time since `open`).
pub(crate) struct GpuMeter {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

impl GpuMeter {
    /// `None` when Windows has no such counter.
    pub(crate) fn open() -> Option<Self> {
        let (mut query, mut counter) = (PDH_HQUERY::default(), PDH_HCOUNTER::default());
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
            return None;
        }
        // A rate needs two readings: this first one only sets the baseline.
        let ready = unsafe {
            PdhAddEnglishCounterW(
                query,
                w!(r"\GPU Engine(*)\Utilization Percentage"),
                0,
                &mut counter,
            )
        } == 0
            && unsafe { PdhCollectQueryData(query) } == 0;
        if !ready {
            unsafe { PdhCloseQuery(query) };
            return None;
        }
        Some(Self { query, counter })
    }

    /// Every engine's busy percentage, by counter instance.
    pub(crate) fn read(&self) -> Vec<(String, f64)> {
        if unsafe { PdhCollectQueryData(self.query) } == 0 {
            counter_values(self.counter)
        } else {
            Vec::new()
        }
    }
}

impl Drop for GpuMeter {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// Every graphics-card engine's busy percentage right now, by counter instance.
/// Empty when Windows has no such counter.
fn gpu_samples() -> Vec<(String, f64)> {
    let Some(meter) = GpuMeter::open() else {
        return Vec::new();
    };
    thread::sleep(GPU_SAMPLE);
    meter.read()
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

/// A close request is sent only if both the app and its window still match.
struct Target {
    process: ProcessIdentity,
    kind: Kind,
    exe: PathBuf,
    title: String,
    windows: Vec<(HWND, ProcessIdentity)>,
}

fn targets(spared: &HashSet<ProcessIdentity>, only: Option<Bounds>, closing: bool) -> Vec<Target> {
    let own = unsafe { GetCurrentProcessId() };
    let windows_dir = windows_dir();
    let mut found = Vec::new();
    for window in game::all_top_level_windows() {
        if window.pid == own || !game::is_app_window(window.hwnd) {
            continue;
        }
        let class = game::window_class(window.hwnd);
        if class == game::CORE_WINDOW || game::window_title(window.hwnd).is_empty() {
            continue;
        }
        let kind = kind_of(&class);
        let pid = if kind == Kind::Hosted {
            let Some(pid) = game::hosted_pid(window.hwnd) else {
                continue;
            };
            pid
        } else {
            window.pid
        };
        let off = only
            .is_some_and(|bounds| window.cloaked || !layout::is_on_monitor(window.hwnd, bounds));
        found.push((pid, kind, window, off));
    }

    // Shared hosts are scoped per window. Ordinary apps are scoped as a group.
    let elsewhere: HashSet<u32> = found
        .iter()
        .filter(|(_, kind, _, off)| *kind == Kind::Plain && *off)
        .map(|(pid, ..)| *pid)
        .collect();
    let mut apps: Vec<Target> = Vec::new();
    for (pid, kind, window, off) in found {
        if off || elsewhere.contains(&pid) || (!closing && (kind != Kind::Plain || window.cloaked))
        {
            continue;
        }
        let Some(owner) = ProcessIdentity::read(window.pid) else {
            continue;
        };
        if let Some(app) = apps.iter_mut().find(|app| app.process.pid == pid) {
            app.windows.push((window.hwnd, owner));
            continue;
        }
        let Some((process, exe)) = eligible_process(pid, spared, &windows_dir, kind) else {
            continue;
        };
        apps.push(Target {
            process,
            kind,
            exe,
            title: game::window_title(window.hwnd),
            windows: vec![(window.hwnd, owner)],
        });
    }
    apps
}

fn windows_dir() -> String {
    std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".to_owned())
        .to_lowercase()
}

/// Recognized windowless apps can be listed and frozen when all displays are in scope.
fn candidates(
    spared: &HashSet<ProcessIdentity>,
    only: Option<Bounds>,
    closing: bool,
) -> Vec<Target> {
    let mut found = targets(spared, only, closing);
    if only.is_some() {
        return found;
    }
    let window_owners: HashSet<_> = if closing {
        found.iter().map(|app| app.process).collect()
    } else {
        // Do not freeze hosted apps or apps whose only windows are cloaked.
        targets(spared, None, true)
            .into_iter()
            .map(|app| app.process)
            .collect()
    };
    let windows_dir = windows_dir();
    found.extend(
        game::processes()
            .into_iter()
            .filter(|(_, _, name)| {
                BACKGROUND.contains(&name.as_str()) || TRAY_APPS.contains(&name.as_str())
            })
            .filter_map(|(pid, _, _)| {
                let (process, exe) = eligible_process(pid, spared, &windows_dir, Kind::Plain)?;
                if window_owners.contains(&process) {
                    return None;
                }
                let title = exe.file_stem()?.to_string_lossy().into_owned();
                Some(Target {
                    process,
                    kind: Kind::Plain,
                    exe,
                    title,
                    windows: Vec::new(),
                })
            }),
    );
    found
}

fn eligible_targets<'a>(
    apps: &'a [Target],
    spared: &'a HashSet<ProcessIdentity>,
    keep: &'a [String],
) -> impl Iterator<Item = &'a Target> {
    apps.iter()
        .filter(move |app| !spared.contains(&app.process) && !is_kept(&app.exe, keep))
}

fn protected_for_action(
    session: &Session,
    keep: &[String],
    require_game: bool,
) -> Result<HashSet<ProcessIdentity>, String> {
    let mut protected = game::kept_families(keep);
    let game = session.resolve();
    if require_game && game.window_owner.is_none() {
        return Err(
            "The game window is no longer verified. Select the running game and try again."
                .to_owned(),
        );
    }
    protected.extend(game.protected);
    Ok(protected)
}

pub(crate) fn suspend_others(
    session: &Session,
    only: Option<Bounds>,
    keep: &[String],
    require_game: bool,
) -> Result<usize, String> {
    let apps = candidates(&session.resolve().protected, only, false);
    let protected = protected_for_action(session, keep, require_game)?;
    resume_all()?;
    let targets: Vec<&Target> = eligible_targets(&apps, &protected, keep)
        .filter(|app| {
            (app.windows.is_empty()
                || app
                    .windows
                    .iter()
                    .any(|&(hwnd, owner)| app.owns_window(hwnd, owner)))
                && verified(app.process).is_some()
        })
        .collect();
    freeze(&targets, record, suspend)
}

/// Writes the whole list to the recovery file, then freezes it, so being killed at any
/// point leaves a record `resume_all` can act on. One that then fails to freeze stays
/// listed: resuming a process that is not frozen does nothing.
fn freeze(
    targets: &[&Target],
    record: impl Fn(&[(u32, u64)]) -> Result<(), String>,
    suspend: impl Fn(ProcessIdentity) -> bool,
) -> Result<usize, String> {
    if targets.is_empty() {
        return Ok(0);
    }
    let listed: Vec<_> = targets
        .iter()
        .map(|app| (app.process.pid, app.process.created))
        .collect();
    record(&listed)?;
    Ok(targets.iter().filter(|app| suspend(app.process)).count())
}

pub(crate) fn closable_apps(session: &Session, only: Option<Bounds>) -> Vec<game::RunningApp> {
    let mut apps = Vec::new();
    for app in candidates(&session.resolve().protected, only, true) {
        if !apps
            .iter()
            .any(|known: &game::RunningApp| game::same_path(&known.exe, &app.exe))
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

pub(crate) struct QuitReport {
    /// Apps that closed when asked.
    pub(crate) closed: usize,
    /// Apps that ignored the request, or have no window to ask, and were ended.
    pub(crate) forced: usize,
    /// Apps that are still running: File Explorer windows, and anything Windows
    /// would not let this app end (elevated or protected programs).
    pub(crate) left: Vec<String>,
}

impl Target {
    fn owns_window(&self, hwnd: HWND, owner: ProcessIdentity) -> bool {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        pid == owner.pid
            && ProcessIdentity::read(pid) == Some(owner)
            && kind_of(&game::window_class(hwnd)) == self.kind
            && (self.kind != Kind::Hosted || game::hosted_pid(hwnd) == Some(self.process.pid))
    }

    fn still_open(&self) -> bool {
        if self.kind == Kind::Folder {
            return self
                .windows
                .iter()
                .any(|&(hwnd, owner)| self.owns_window(hwnd, owner));
        }
        ProcessIdentity::read(self.process.pid) == Some(self.process)
    }

    fn request_close(&self, only: Option<Bounds>) {
        if self.kind == Kind::Plain
            && only.is_some_and(|bounds| {
                self.windows
                    .iter()
                    .any(|&(hwnd, _)| !layout::is_on_monitor(hwnd, bounds))
            })
        {
            return;
        }
        for &(hwnd, owner) in &self.windows {
            if self.owns_window(hwnd, owner)
                && only.is_none_or(|bounds| layout::is_on_monitor(hwnd, bounds))
            {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
    }
}

/// Sends one normal close request to each verified window, waits `CLOSE_WAIT` for
/// the apps to go, then ends by force whatever ignored it (an unanswered save
/// prompt, an app that hides in the tray) and the recognized apps with no window.
/// Unsaved work in a forced app is lost. File Explorer is the shell, so its
/// windows are asked once and never forced.
pub(crate) fn close_others(
    session: &Session,
    only: Option<Bounds>,
    keep: &[String],
    require_game: bool,
) -> Result<QuitReport, String> {
    let apps = candidates(&session.resolve().protected, only, true);
    let spared = protected_for_action(session, keep, require_game)?;
    let mut requested = Vec::new();
    let mut windowless = Vec::new();
    for app in eligible_targets(&apps, &spared, keep) {
        if !app.still_open() {
            continue;
        }
        if app.windows.is_empty() {
            windowless.push(app);
        } else {
            app.request_close(only);
            requested.push(app);
        }
    }
    let started = Instant::now();
    while started.elapsed() < CLOSE_WAIT && requested.iter().any(|app| app.still_open()) {
        thread::sleep(CLOSE_POLL);
    }
    let ignored: Vec<&Target> = requested
        .iter()
        .copied()
        .filter(|app| app.still_open())
        .collect();
    let closed = requested.len() - ignored.len();
    let stuck: Vec<&Target> = ignored.into_iter().chain(windowless).collect();
    let (forced, left) = force_close(&stuck, terminate);
    Ok(QuitReport {
        closed,
        forced,
        left,
    })
}

/// Ends each app that may be ended, and returns how many went and the titles of
/// those still running. `end` says whether one process is gone.
fn force_close(
    stuck: &[&Target],
    end: impl Fn(ProcessIdentity) -> bool,
) -> (usize, Vec<String>) {
    let (mut forced, mut left) = (0, Vec::new());
    for app in stuck {
        if app.kind != Kind::Folder && end(app.process) {
            forced += 1;
        } else {
            left.push(app.title.clone());
        }
    }
    (forced, left)
}

/// Ends a process by force and waits for Windows to finish it. Refuses a pid that
/// now belongs to another process, so a recycled id is never hit.
fn terminate(identity: ProcessIdentity) -> bool {
    let Ok(process) = (unsafe {
        OpenProcess(
            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            identity.pid,
        )
    }) else {
        return false;
    };
    let process = unsafe { Owned::new(process) };
    ProcessIdentity::from_handle(identity.pid, *process) == Some(identity)
        && unsafe { TerminateProcess(*process, 1) }.is_ok()
        && unsafe { WaitForSingleObject(*process, FORCE_WAIT_MS) } == WAIT_OBJECT_0
}

pub(crate) fn resume_all() -> Result<(), String> {
    let Some(path) = gui::recovery_file(SUSPENDED_FILE) else {
        return Ok(());
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Could not read the freeze recovery list: {error}")),
    };
    let remaining = resume(&parse(&text));
    if remaining.is_empty() {
        fs::remove_file(path)
            .map_err(|error| format!("Could not clear the freeze recovery list: {error}"))
    } else {
        record(&remaining)?;
        Err(format!(
            "Windows could not resume {} app(s). Retry Resume frozen apps.",
            remaining.len()
        ))
    }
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
pub(crate) fn free_memory(
    session: &Session,
    keep: &[String],
    require_game: bool,
) -> Result<MemoryReport, String> {
    let before = available_memory();
    let apps = candidates(&session.resolve().protected, None, false);
    let spared = protected_for_action(session, keep, require_game)?;
    let trimmed = eligible_targets(&apps, &spared, keep)
        .filter(|app| trim(app.process))
        .count();
    Ok(MemoryReport {
        trimmed,
        before,
        after: available_memory(),
    })
}

fn trim(identity: ProcessIdentity) -> bool {
    let Ok(process) = (unsafe {
        OpenProcess(
            PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            identity.pid,
        )
    }) else {
        return false;
    };
    let process = unsafe { Owned::new(process) };
    ProcessIdentity::from_handle(identity.pid, *process) == Some(identity)
        && unsafe { SetProcessWorkingSetSize(*process, usize::MAX, usize::MAX) }.is_ok()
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

fn is_protected(
    identity: ProcessIdentity,
    path: &Path,
    spared: &HashSet<ProcessIdentity>,
    windows_dir: &str,
    kind: Kind,
) -> bool {
    let full = path.to_string_lossy().replace('/', "\\").to_lowercase();
    spared.contains(&identity)
        || (kind == Kind::Plain
            && full
                .strip_prefix(windows_dir)
                .is_some_and(|suffix| suffix.starts_with('\\')))
}

fn eligible_process(
    pid: u32,
    spared: &HashSet<ProcessIdentity>,
    windows_dir: &str,
    kind: Kind,
) -> Option<(ProcessIdentity, PathBuf)> {
    if pid == unsafe { GetCurrentProcessId() } {
        return None;
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let process = unsafe { Owned::new(process) };
    let identity = ProcessIdentity::from_handle(pid, *process)?;
    let path = game::process_path_from_handle(*process)?;
    let mut critical = BOOL::default();
    if is_protected(identity, &path, spared, windows_dir, kind)
        || unsafe { IsProcessCritical(*process, &mut critical) }.is_err()
        || critical.as_bool()
        || !same_interactive_user(*process)
    {
        return None;
    }
    (ProcessIdentity::read(pid) == Some(identity)).then_some((identity, path))
}

fn query_token(process: HANDLE) -> Option<Owned<HANDLE>> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    Some(unsafe { Owned::new(token) })
}

fn token_session(token: HANDLE) -> Option<u32> {
    let mut session = 0_u32;
    let mut size = 0;
    unsafe {
        GetTokenInformation(
            token,
            TokenSessionId,
            Some((&raw mut session).cast()),
            size_of::<u32>() as u32,
            &mut size,
        )
    }
    .ok()?;
    Some(session)
}

fn token_user(token: HANDLE) -> Option<Vec<usize>> {
    let mut size = 0;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut size) };
    if size < size_of::<TOKEN_USER>() as u32 {
        return None;
    }
    let mut buffer = vec![0_usize; (size as usize).div_ceil(size_of::<usize>())];
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        )
    }
    .ok()?;
    Some(buffer)
}

fn same_interactive_user(process: HANDLE) -> bool {
    let (Some(ours), Some(theirs)) = (
        query_token(unsafe { GetCurrentProcess() }),
        query_token(process),
    ) else {
        return false;
    };
    let session = token_session(*ours);
    if session.is_none() || session == Some(0) || token_session(*theirs) != session {
        return false;
    }
    let (Some(ours), Some(theirs)) = (token_user(*ours), token_user(*theirs)) else {
        return false;
    };
    // The TOKEN_USER and its SID are both in this aligned, live buffer.
    unsafe {
        EqualSid(
            (*ours.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*theirs.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        )
        .is_ok()
    }
}

fn suspend(identity: ProcessIdentity) -> bool {
    verified(identity).is_some_and(|process| unsafe { NtSuspendProcess(*process) } >= 0)
}

/// The process behind `identity`, opened for suspend and resume, if it is still the same one.
fn verified(identity: ProcessIdentity) -> Option<Owned<HANDLE>> {
    let process = open(identity.pid)?;
    (ProcessIdentity::from_handle(identity.pid, *process) == Some(identity)).then_some(process)
}

fn resume(frozen: &[(u32, u64)]) -> Vec<(u32, u64)> {
    frozen
        .iter()
        .copied()
        .filter(|&(pid, created)| {
            let identity = ProcessIdentity { pid, created };
            let Some(process) = open(pid) else {
                return ProcessIdentity::read(pid) == Some(identity);
            };
            ProcessIdentity::from_handle(pid, *process) == Some(identity)
                && unsafe { NtResumeProcess(*process) } < 0
        })
        .collect()
}

fn open(pid: u32) -> Option<Owned<HANDLE>> {
    let process = unsafe {
        OpenProcess(
            PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }
    .ok()?;
    Some(unsafe { Owned::new(process) })
}

fn record(frozen: &[(u32, u64)]) -> Result<(), String> {
    let path = gui::recovery_file(SUSPENDED_FILE)
        .ok_or_else(|| "The recovery folder is unavailable.".to_owned())?;
    gui::write_recovery(&path, &format(frozen))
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

    /// Reads this machine's counter; a machine without one passes untested.
    #[test]
    fn the_graphics_card_meter_names_every_engine_by_pid() {
        let Some(meter) = GpuMeter::open() else {
            return;
        };
        thread::sleep(Duration::from_millis(1200));
        let samples = meter.read();
        assert!(
            samples.iter().all(|(name, _)| gpu_pid(name).is_some()),
            "{samples:?}"
        );
    }

    #[test]
    fn cleanup_requires_a_verified_game_until_the_user_confirms_otherwise() {
        let session = Session::default();
        assert!(protected_for_action(&session, &[], true).is_err());
        assert!(
            protected_for_action(&session, &[], false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn cleanup_spares_game_identities_and_the_same_keep_paths_for_each_action() {
        let make = |pid, path: &str| Target {
            process: ProcessIdentity { pid, created: 1 },
            kind: Kind::Plain,
            exe: PathBuf::from(path),
            title: path.to_owned(),
            windows: Vec::new(),
        };
        let apps = [
            make(10, r"D:\game.exe"),
            make(20, r"D:\Discord.exe"),
            make(30, r"D:\OBS.exe"),
        ];
        let protected = HashSet::from([apps[0].process]);
        let keep = vec!["d:/discord.EXE".to_owned()];
        assert_eq!(
            eligible_targets(&apps, &protected, &keep)
                .map(|app| app.process.pid)
                .collect::<Vec<_>>(),
            [30]
        );
    }

    fn plain(pid: u32) -> Target {
        Target {
            process: ProcessIdentity { pid, created: 1 },
            kind: Kind::Plain,
            exe: PathBuf::new(),
            title: String::new(),
            windows: Vec::new(),
        }
    }

    #[test]
    fn freezing_writes_the_whole_list_before_the_first_suspend() {
        let apps = [plain(1), plain(2), plain(3)];
        let targets: Vec<&Target> = apps.iter().collect();
        let log = std::cell::RefCell::new(Vec::new());
        let frozen = freeze(
            &targets,
            |list| {
                log.borrow_mut().push(format!("record {}", list.len()));
                Ok(())
            },
            |identity| {
                log.borrow_mut().push(format!("suspend {}", identity.pid));
                identity.pid != 2
            },
        );
        // Process 2 fails to freeze: it stays listed, and the count is what really froze.
        assert_eq!(frozen, Ok(2));
        assert_eq!(
            *log.borrow(),
            ["record 3", "suspend 1", "suspend 2", "suspend 3"]
        );
    }

    #[test]
    fn nothing_freezes_when_the_list_cannot_be_written() {
        let apps = [plain(1), plain(2)];
        let targets: Vec<&Target> = apps.iter().collect();
        let suspended = std::cell::Cell::new(0);
        let frozen = freeze(
            &targets,
            |_| Err("disk full".to_owned()),
            |_| {
                suspended.set(suspended.get() + 1);
                true
            },
        );
        assert_eq!(frozen, Err("disk full".to_owned()));
        assert_eq!(suspended.get(), 0);
    }

    #[test]
    fn a_disposable_process_stays_frozen_and_resumes_from_its_record() {
        use std::{
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;

        let mut child = Command::new("ping.exe")
            .args(["-n", "2", "127.0.0.1"])
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        let identity = ProcessIdentity::read(child.id()).unwrap();
        let reused = ProcessIdentity {
            created: identity.created.saturating_sub(1),
            ..identity
        };
        assert!(!suspend(reused));
        assert!(suspend(identity));
        thread::sleep(Duration::from_millis(1600));
        let stayed_frozen = child.try_wait().unwrap().is_none();
        let record = format(&[(identity.pid, identity.created)]);
        let remaining = resume(&parse(&record));
        let deadline = Instant::now() + Duration::from_secs(4);
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        let exited = child.try_wait().unwrap().is_some();
        if !exited {
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(stayed_frozen && remaining.is_empty() && exited);
    }

    #[test]
    fn force_close_ends_apps_but_never_file_explorer_and_lists_what_survives() {
        let mut folder = plain(2);
        folder.kind = Kind::Folder;
        let (a, b) = (plain(1), plain(3));
        let (forced, left) = force_close(&[&a, &folder, &b], |identity| identity.pid == 1);
        assert_eq!(forced, 1);
        assert_eq!(left.len(), 2);
    }

    #[test]
    fn terminate_ends_a_disposable_process_and_refuses_a_recycled_pid() {
        use std::{
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;

        let mut child = Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        let identity = ProcessIdentity::read(child.id()).unwrap();
        let recycled = ProcessIdentity {
            created: identity.created.saturating_sub(1),
            ..identity
        };
        let refused = !terminate(recycled) && child.try_wait().unwrap().is_none();
        let ended = terminate(identity);
        let exited = child.try_wait().unwrap().is_some();
        if !exited {
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(refused && ended && exited);
    }

    #[test]
    fn quit_posts_a_close_message_and_leaves_the_window_available_for_a_save_prompt() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, MSG, PM_REMOVE, PeekMessageW, WS_OVERLAPPEDWINDOW,
        };
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("Disposable cleanup test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let process = ProcessIdentity::read(std::process::id()).unwrap();
        let app = Target {
            process,
            kind: Kind::Plain,
            exe: std::env::current_exe().unwrap(),
            title: "Disposable cleanup test".to_owned(),
            windows: vec![(hwnd, process)],
        };
        app.request_close(None);
        let mut message = MSG::default();
        let received =
            unsafe { PeekMessageW(&mut message, Some(hwnd), WM_CLOSE, WM_CLOSE, PM_REMOVE) }
                .as_bool();
        let still_open = app.owns_window(hwnd, process);
        unsafe { DestroyWindow(hwnd) }.unwrap();
        assert!(received && still_open);
    }

    #[test]
    fn recovery_list_round_trips_and_system_apps_are_protected() {
        let frozen = vec![(4_u32, 133_000_000_000_000_000_u64), (812, 7)];
        assert_eq!(parse(&format(&frozen)), frozen);
        assert!(parse("garbage\n12\n").is_empty());

        let windows = r"c:\windows";
        let spared = HashSet::from([ProcessIdentity {
            pid: 77,
            created: 1,
        }]);
        let check = |pid: u32, path: &str| {
            is_protected(
                ProcessIdentity { pid, created: 1 },
                Path::new(path),
                &spared,
                windows,
                Kind::Plain,
            )
        };
        assert!(check(1, r"C:\Windows\System32\taskmgr.exe"));
        assert!(!check(1, r"C:\Program Files\Discord\Discord.exe"));
        // The game is spared by pid, whatever its exe is called.
        assert!(check(77, r"D:\Games\Elden\game-shipping.exe"));
        assert!(!check(78, r"D:\Games\Elden\game-shipping.exe"));
        assert!(!check(1, r"C:\Program Files\Notepad++\notepad++.exe"));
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
    fn a_working_set_can_be_trimmed_and_memory_is_measured() {
        // Only this test process: the real thing trims everyone else's.
        assert!(trim(ProcessIdentity::read(std::process::id()).unwrap()));
        assert!(available_memory() > 0);
    }

    #[test]
    fn folders_and_store_apps_are_closable() {
        let windows = r"c:\windows";
        let spared = HashSet::new();
        let protected = |path: &str, kind| {
            is_protected(
                ProcessIdentity { pid: 1, created: 1 },
                Path::new(path),
                &spared,
                windows,
                kind,
            )
        };
        assert!(protected(r"C:\Windows\explorer.exe", Kind::Plain));
        assert!(!protected(r"C:\Windows\explorer.exe", Kind::Folder));
        assert!(!protected(
            r"C:\Windows\ImmersiveControlPanel\SystemSettings.exe",
            Kind::Hosted
        ));
        assert!(!protected(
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

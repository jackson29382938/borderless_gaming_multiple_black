use std::{
    collections::HashMap,
    ffi::{OsString, c_void},
    mem::size_of,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, HWND, LPARAM, RECT},
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_LIMIT_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        },
        System::Threading::{
            AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, INFINITE, OpenProcess,
            PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            QueryFullProcessImageNameW, WaitForSingleObject,
        },
        UI::WindowsAndMessaging::{
            EnumChildWindows, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
            GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
            GetWindowTextW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST,
            IsIconic, IsWindow, IsWindowVisible, IsZoomed, SW_RESTORE, SWP_FRAMECHANGED,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
            SetForegroundWindow, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, ShowWindow,
            SwitchToThisWindow, WINDOWPLACEMENT, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_CLIENTEDGE,
            WS_EX_DLGMODALFRAME, WS_EX_STATICEDGE, WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE,
            WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
        },
    },
    core::{BOOL, PCWSTR, PWSTR},
};

use crate::display::Bounds;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const POLL_ATTEMPTS: u32 = 60;

/// How often, and for how long, a game's window is checked after it is placed.
/// Many games put their title bar or old size back once they finish loading.
const GUARD_INTERVAL: Duration = Duration::from_millis(500);
const GUARD_ATTEMPTS: u32 = 120;
/// A game that keeps undoing the placement is left alone after this many fixes.
const GUARD_FIXES: u32 = 8;

/// Counts placements, so the thread guarding an earlier one stops as soon as the
/// window is given back or another game is started.
static PLACEMENT: AtomicU32 = AtomicU32::new(0);

/// Stops any thread still guarding a game window.
pub fn stop_guarding() {
    PLACEMENT.fetch_add(1, Ordering::SeqCst);
}

/// A launched game that quits sooner than this is assumed to be a launcher stub
/// handing off to another process, so its exit does not end Gaming Mode.
pub const LAUNCHER_HANDOFF_GRACE: Duration = Duration::from_secs(15);

/// Windows owned by the shell rather than by an app the user would pick.
const SHELL_PROCESSES: [&str; 6] = [
    "explorer.exe",
    "applicationframehost.exe",
    "textinputhost.exe",
    "searchhost.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
];

/// An app with a visible window, offered in the "running apps" picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunningApp {
    pub title: String,
    pub exe: PathBuf,
}

/// How to put an adopted window back the way it was.
#[derive(Clone, Copy, Debug)]
pub struct Undo {
    hwnd: HWND,
    style: isize,
    ex_style: isize,
    /// Where the window was and whether it was normal, maximized or minimized.
    placement: WINDOWPLACEMENT,
}

impl Undo {
    fn capture(hwnd: HWND) -> Self {
        Self {
            hwnd,
            style: unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) },
            ex_style: unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) },
            placement: placement(hwnd),
        }
    }

    pub fn apply(self) {
        stop_guarding();
        if !unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
            return;
        }
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, self.style);
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, self.ex_style);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPlacement(self.hwnd, &self.placement);
        }
    }
}

fn placement(hwnd: HWND) -> WINDOWPLACEMENT {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetWindowPlacement(hwnd, &mut placement) };
    placement
}

/// A Job Object holding a launched game and everything it starts, so a stub that
/// hands off to the real game executable is still followed until all of it quits.
pub struct Job(isize);

impl Job {
    fn handle(&self) -> HANDLE {
        HANDLE(self.0 as *mut c_void)
    }

    /// An empty job, or `None` if Windows refuses one.
    fn create() -> Option<Self> {
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok()?;
        let job = Self(handle.0 as isize);
        // Let a child that explicitly breaks away still launch, just untracked.
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_BREAKAWAY_OK,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            SetInformationJobObject(
                job.handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .ok()?;
        Some(job)
    }

    fn assign(&self, child: &Child) -> windows::core::Result<()> {
        unsafe { AssignProcessToJobObject(self.handle(), HANDLE(child.as_raw_handle())) }
    }

    /// True while any process in the job runs; a failed query counts as running
    /// so a hiccup never ends Gaming Mode under a live game.
    fn is_running(&self) -> bool {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let queried = unsafe {
            QueryInformationJobObject(
                Some(self.handle()),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        };
        queried.is_err() || info.ActiveProcesses > 0
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle()) };
    }
}

/// The process a mode switch is following.
pub struct Started {
    pub pid: u32,
    /// The app was already running and was adopted rather than launched.
    pub adopted: bool,
    pub undo: Option<Undo>,
    /// Set for a launched game, so processes it hands off to are followed too.
    pub job: Option<Job>,
    /// Something the user should know, e.g. the window could not be placed.
    pub warning: Option<String>,
}

/// Adopts `exe` if it is already running, otherwise launches it. When `area` is
/// given the window is made borderless on that rectangle.
pub fn start(exe: &Path, area: Option<Bounds>) -> Result<Started, String> {
    if let Some(window) = running_instance(exe) {
        let (undo, warning) = match area {
            Some(area) => {
                let undo = Undo::capture(window.hwnd);
                (Some(undo), place(window.hwnd, area).err().map(warn))
            }
            None => {
                bring_to_front(window.hwnd);
                (None, None)
            }
        };
        return Ok(Started {
            pid: window.pid,
            adopted: true,
            undo,
            job: None,
            warning,
        });
    }
    // Running with no visible window (still loading, in the tray, on another
    // desktop): follow it rather than start a second copy, and place its window
    // once one shows up.
    if let Some(pid) = running_root(exe) {
        if let Some(area) = area {
            let exe = exe.to_path_buf();
            thread::spawn(move || place_window(pid, &exe, area));
        }
        return Ok(Started {
            pid,
            adopted: true,
            undo: None,
            job: None,
            warning: None,
        });
    }

    let mut command = Command::new(exe);
    if let Some(dir) = exe.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        command.current_dir(dir);
    }
    let child = command
        .spawn()
        .map_err(|error| format!("Could not start {}: {error}", exe.display()))?;
    let pid = child.id();
    // ponytail: joined just after spawn, so a stub's first instants go untracked;
    // CREATE_SUSPENDED would close that gap if a launcher ever races it.
    let job = Job::create().filter(|job| job.assign(&child).is_ok());
    if let Some(area) = area {
        let exe = exe.to_path_buf();
        thread::spawn(move || place_window(pid, &exe, area));
    }
    Ok(Started {
        pid,
        adopted: false,
        undo: None,
        job,
        warning: None,
    })
}

/// Calls `on_exit` once process `pid` (and, with a `job`, everything it started)
/// has been running at least `grace` and quits.
pub fn watch(
    pid: u32,
    job: Option<Job>,
    grace: Duration,
    on_exit: impl FnOnce() + Send + 'static,
) -> Result<(), String> {
    let started = Instant::now();
    if let Some(job) = job {
        thread::spawn(move || {
            while job.is_running() {
                thread::sleep(POLL_INTERVAL);
            }
            if started.elapsed() >= grace {
                on_exit();
            }
        });
        return Ok(());
    }
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
        .map_err(|error| format!("Could not watch process {pid}: {error}"))?;
    // HANDLE is not Send; the raw value is, and the thread owns it from here on.
    let raw = process.0 as isize;
    thread::spawn(move || {
        let process = HANDLE(raw as *mut c_void);
        unsafe { WaitForSingleObject(process, INFINITE) };
        let _ = unsafe { CloseHandle(process) };
        if started.elapsed() >= grace {
            on_exit();
        }
    });
    Ok(())
}

/// Visible apps the user could pick, one per executable, sorted by title.
pub fn running_apps() -> Vec<RunningApp> {
    let own = unsafe { GetCurrentProcessId() };
    let mut paths: HashMap<u32, Option<PathBuf>> = HashMap::new();
    let mut best: HashMap<String, (i64, RunningApp)> = HashMap::new();

    for window in top_level_windows() {
        if window.pid == own || !is_app_window(window.hwnd) {
            continue;
        }
        let title = window_title(window.hwnd);
        let exe = paths
            .entry(window.pid)
            .or_insert_with(|| process_path(window.pid));
        let Some(exe) = exe.clone().filter(|_| !title.is_empty()) else {
            continue;
        };
        let key = exe.to_string_lossy().to_lowercase();
        let shell = exe.file_name().is_some_and(|name| {
            SHELL_PROCESSES.contains(&name.to_string_lossy().to_lowercase().as_str())
        });
        if shell || best.get(&key).is_some_and(|(area, _)| *area >= window.area) {
            continue;
        }
        best.insert(key, (window.area, RunningApp { title, exe }));
    }

    let mut apps = best.into_values().map(|(_, app)| app).collect::<Vec<_>>();
    apps.sort_by_cached_key(|app| app.title.to_lowercase());
    apps
}

pub(crate) struct Window {
    pub(crate) hwnd: HWND,
    pub(crate) pid: u32,
    area: i64,
    /// Hidden by the shell: on another virtual desktop or a suspended Store app.
    cloaked: bool,
}

unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let windows = unsafe { &mut *(lparam.0 as *mut Vec<Window>) };
    let mut rect = RECT::default();
    let mut cloaked = 0_u32;
    // Cloaked windows (other virtual desktops, suspended UWP apps) report as visible.
    let _ = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    // A minimized window's own rectangle is a tiny one parked off screen; its size
    // is where it returns to.
    let sized = if unsafe { IsIconic(hwnd) }.as_bool() {
        rect = placement(hwnd).rcNormalPosition;
        true
    } else {
        unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
    };
    if unsafe { IsWindowVisible(hwnd) }.as_bool() && sized {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        windows.push(Window {
            hwnd,
            pid,
            area: i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top),
            cloaked: cloaked != 0,
        });
    }
    true.into()
}

/// Windows on screen right now: visible and not cloaked.
pub(crate) fn top_level_windows() -> Vec<Window> {
    let mut windows = all_top_level_windows();
    windows.retain(|window| !window.cloaked);
    windows
}

/// Visible windows including the cloaked ones, which are still open apps.
pub(crate) fn all_top_level_windows() -> Vec<Window> {
    let mut windows = Vec::new();
    let _ = unsafe { EnumWindows(Some(collect), LPARAM((&raw mut windows) as isize)) };
    windows
}

pub(crate) const CORE_WINDOW: &str = "Windows.UI.Core.CoreWindow";

unsafe extern "system" fn find_core_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if window_class(hwnd) != CORE_WINDOW {
        return true.into();
    }
    let found = unsafe { &mut *(lparam.0 as *mut Option<u32>) };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    *found = Some(pid);
    false.into()
}

/// The process of the Store app drawn inside an ApplicationFrameHost window.
pub(crate) fn hosted_pid(frame: HWND) -> Option<u32> {
    let mut found = None;
    let _ = unsafe {
        EnumChildWindows(
            Some(frame),
            Some(find_core_window),
            LPARAM((&raw mut found) as isize),
        )
    };
    // A suspended app's window is cloaked and stands apart from its frame.
    found.or_else(|| {
        let title = window_title(frame);
        all_top_level_windows().into_iter().find_map(|window| {
            (window_class(window.hwnd) == CORE_WINDOW && window_title(window.hwnd) == title)
                .then_some(window.pid)
        })
    })
}

pub(crate) fn window_class(hwnd: HWND) -> String {
    let mut buffer = [0_u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..len])
}

/// A normal, user-facing window: unowned and not a tool palette.
pub(crate) fn is_app_window(hwnd: HWND) -> bool {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    unsafe { GetWindow(hwnd, GW_OWNER) }.is_err()
        && (style & WS_EX_TOOLWINDOW.0 == 0 || style & WS_EX_APPWINDOW.0 != 0)
}

pub(crate) fn window_title(hwnd: HWND) -> String {
    let mut buffer = [0_u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..len])
}

pub(crate) fn process_path(pid: u32) -> Option<PathBuf> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = [0_u16; 1024];
    let mut len = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    };
    let _ = unsafe { CloseHandle(process) };
    result.ok()?;
    Some(PathBuf::from(OsString::from_wide(&buffer[..len as usize])))
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let normalize = |path: &Path| path.to_string_lossy().replace('/', "\\").to_lowercase();
    normalize(a) == normalize(b)
}

/// The main window of any running copy of `exe`: an unowned one beats a splash
/// screen or dialog, then the biggest wins.
fn running_instance(exe: &Path) -> Option<Window> {
    let mut paths: HashMap<u32, Option<PathBuf>> = HashMap::new();
    top_level_windows()
        .into_iter()
        .filter(|window| {
            paths
                .entry(window.pid)
                .or_insert_with(|| process_path(window.pid))
                .as_deref()
                .is_some_and(|path| same_path(path, exe))
        })
        .max_by_key(|window| (is_app_window(window.hwnd), window.area))
}

/// Every running process as (pid, parent pid, lowercase file name).
pub(crate) fn processes() -> Vec<(u32, u32, String)> {
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while more {
        let len = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
        found.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
        more = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snapshot) };
    found
}

/// Every running copy of `exe` as (pid, parent pid), window or not. A copy whose
/// path cannot be read still counts by file name, since a duplicate launch is worse.
pub(crate) fn copies(exe: &Path) -> Vec<(u32, u32)> {
    let Some(name) = exe
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
    else {
        return Vec::new();
    };
    let own = unsafe { GetCurrentProcessId() };
    processes()
        .into_iter()
        .filter(|(pid, _, file)| {
            *pid != own
                && *file == name
                && process_path(*pid).is_none_or(|path| same_path(&path, exe))
        })
        .map(|(pid, parent, _)| (pid, parent))
        .collect()
}

/// A running copy of `exe`, window or not: the one whose parent is not itself a
/// copy, so a game with helper processes is followed from its root.
fn running_root(exe: &Path) -> Option<u32> {
    let copies = copies(exe);
    copies
        .iter()
        .find(|(_, parent)| copies.iter().all(|(pid, _)| pid != parent))
        .or(copies.first())
        .map(|&(pid, _)| pid)
}

// ponytail: finds the window by the started PID, then by exe path, so a game that
// restarts itself is still found; a launcher stub that hands off to a different exe is
// not. Elevated games cannot be moved (UIPI), which is reported only when adopted.
fn place_window(pid: u32, exe: &Path, bounds: Bounds) {
    let mut previous = None;
    for _ in 0..POLL_ATTEMPTS {
        thread::sleep(POLL_INTERVAL);
        let found = find_window(pid).or_else(|| running_instance(exe).map(|window| window.hwnd));
        // The same window on two polls in a row means it is past its splash screen.
        if found.is_some() && found == previous {
            if let Some(hwnd) = found {
                let _ = place(hwnd, bounds);
            }
            return;
        }
        previous = found;
    }
}

fn find_window(pid: u32) -> Option<HWND> {
    top_level_windows()
        .into_iter()
        .filter(|window| window.pid == pid)
        .max_by_key(|window| (is_app_window(window.hwnd), window.area))
        .map(|window| window.hwnd)
}

/// Makes a window borderless on `bounds`, raises it and keeps it there.
fn place(hwnd: HWND, bounds: Bounds) -> windows::core::Result<()> {
    let placed = make_borderless(hwnd, bounds);
    bring_to_front(hwnd);
    if placed.is_ok() {
        guard(hwnd, bounds);
    }
    placed
}

fn warn(error: windows::core::Error) -> String {
    if error.code() == E_ACCESSDENIED {
        "The game runs as administrator, so Windows will not let this app move it. \
         Start this app as administrator too."
            .into()
    } else {
        format!("Could not place the game's window: {error}")
    }
}

/// True when a window has no title bar or sizing frame and sits on `bounds`.
fn is_placed(style: u32, rect: RECT, bounds: Bounds) -> bool {
    let near = |a: i32, b: i32| (a - b).abs() <= 2;
    style & (WS_CAPTION | WS_THICKFRAME).0 == 0
        && near(rect.left, bounds.x)
        && near(rect.top, bounds.y)
        && near(rect.right - rect.left, bounds.width as i32)
        && near(rect.bottom - rect.top, bounds.height as i32)
}

/// Puts a placed window back on `bounds` whenever the game undoes it, for a
/// while after the placement. A minimized window is left alone.
fn guard(hwnd: HWND, bounds: Bounds) {
    let id = PLACEMENT.fetch_add(1, Ordering::SeqCst) + 1;
    // HWND is not Send; the raw value is.
    let raw = hwnd.0 as isize;
    thread::spawn(move || {
        let hwnd = HWND(raw as *mut c_void);
        let mut fixes = 0;
        for _ in 0..GUARD_ATTEMPTS {
            thread::sleep(GUARD_INTERVAL);
            if PLACEMENT.load(Ordering::SeqCst) != id || !unsafe { IsWindow(Some(hwnd)) }.as_bool()
            {
                return;
            }
            let mut rect = RECT::default();
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
            if unsafe { IsIconic(hwnd) }.as_bool()
                || unsafe { GetWindowRect(hwnd, &mut rect) }.is_err()
                || is_placed(style, rect, bounds)
            {
                continue;
            }
            if fixes == GUARD_FIXES {
                return;
            }
            fixes += 1;
            let _ = make_borderless(hwnd, bounds);
        }
    });
}

/// Puts a window above every other normal window and gives it the foreground.
/// Windows only lets the foreground thread do that, so this borrows its input
/// queue for the call.
fn bring_to_front(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        // Topmost then back lifts it past windows that were raised later, and
        // leaves the screen-area covers and the taskbar ordered as they were.
        let keep = SWP_NOMOVE | SWP_NOSIZE;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, keep | SWP_SHOWWINDOW);
        let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, keep);
        let ours = GetCurrentThreadId();
        let theirs = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let attached =
            theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(ours, theirs, false);
        }
        // Windows still refuses the foreground to some apps; this call does not.
        if GetForegroundWindow() != hwnd {
            SwitchToThisWindow(hwnd, true);
        }
    }
}

/// Strips the title bar, frame and borders and puts the window on `bounds`. The
/// error is the move failing, typically access denied for an elevated game.
fn make_borderless(hwnd: HWND, bounds: Bounds) -> windows::core::Result<()> {
    let chrome = (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0;
    let edges = (WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE).0;
    unsafe {
        // A maximized or minimized window ignores a new size until it is restored.
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        SetWindowLongPtrW(hwnd, GWL_STYLE, ((style & !chrome) | WS_POPUP.0) as isize);
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex_style & !edges) as isize);
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            bounds.x,
            bounds.y,
            bounds.width as i32,
            bounds.height as i32,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn starting_a_missing_exe_reports_an_error() {
        let error = start(Path::new(r"C:\definitely\missing\game.exe"), None)
            .err()
            .unwrap();
        assert!(error.contains("Could not start"), "{error}");
    }

    #[test]
    fn a_process_path_is_found_and_matched_ignoring_case_and_slashes() {
        let exe = std::env::current_exe().unwrap();
        let found = process_path(std::process::id()).unwrap();
        assert!(same_path(&found, &exe));

        let sloppy = exe.to_string_lossy().replace('\\', "/").to_uppercase();
        assert!(same_path(&found, Path::new(&sloppy)));
    }

    #[test]
    fn a_window_counts_as_placed_only_without_a_title_bar_and_on_the_area() {
        let bounds = Bounds {
            x: 1920,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let on_area = RECT {
            left: 1921,
            top: 0,
            right: 4480,
            bottom: 1440,
        };
        assert!(is_placed(WS_POPUP.0, on_area, bounds));
        assert!(!is_placed(WS_POPUP.0 | WS_CAPTION.0, on_area, bounds));
        assert!(!is_placed(WS_POPUP.0 | WS_THICKFRAME.0, on_area, bounds));
        let moved = RECT { left: 0, ..on_area };
        assert!(!is_placed(WS_POPUP.0, moved, bounds));
    }

    #[test]
    fn a_running_game_without_a_window_is_adopted_not_launched_again() {
        // ping has no window, like a game that is still loading or sits in the tray.
        let mut running = Command::new("ping")
            .args(["-n", "20", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let exe = process_path(running.id()).unwrap();

        let started = start(&exe, None);
        let _ = running.kill();
        let _ = running.wait();

        let started = started.unwrap();
        assert!(started.adopted);
        assert!(started.job.is_none());
    }

    #[test]
    fn watching_a_process_reports_its_exit() {
        let mut child = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        let (sender, receiver) = mpsc::channel();
        watch(child.id(), None, Duration::ZERO, move || {
            let _ = sender.send(());
        })
        .unwrap();
        child.wait().unwrap();
        receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_stub_that_hands_off_is_followed_until_its_child_quits() {
        // `start /b` leaves ping running after cmd itself has exited.
        let mut stub = Command::new("cmd")
            .args(["/c", "start /b ping -n 5 127.0.0.1 > nul"])
            .spawn()
            .unwrap();
        let job = Job::create()
            .filter(|job| job.assign(&stub).is_ok())
            .unwrap();
        let (sender, receiver) = mpsc::channel();
        watch(stub.id(), Some(job), Duration::ZERO, move || {
            let _ = sender.send(());
        })
        .unwrap();
        stub.wait().unwrap();
        assert!(receiver.recv_timeout(Duration::from_millis(1500)).is_err());
        receiver.recv_timeout(Duration::from_secs(15)).unwrap();
    }

    #[test]
    fn a_quick_exit_inside_the_grace_period_is_ignored() {
        let mut child = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        let (sender, receiver) = mpsc::channel();
        watch(child.id(), None, Duration::from_secs(60), move || {
            let _ = sender.send(());
        })
        .unwrap();
        child.wait().unwrap();
        assert!(receiver.recv_timeout(Duration::from_millis(500)).is_err());
    }
}

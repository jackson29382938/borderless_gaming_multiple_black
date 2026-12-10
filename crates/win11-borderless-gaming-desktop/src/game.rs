use std::{
    collections::{HashMap, HashSet},
    ffi::{OsString, c_void},
    mem::{offset_of, size_of},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, E_ACCESSDENIED, ERROR_MORE_DATA, FILETIME, HANDLE, HWND, LPARAM, RECT,
        },
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize, IPersistFile, STGM_READ,
        },
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
            JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
            JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject,
        },
        System::SystemInformation::GetSystemTimeAsFileTime,
        System::Threading::{
            AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, GetProcessTimes, INFINITE,
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
        },
        UI::Shell::{
            IShellLinkW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
            ShellLink,
        },
        UI::WindowsAndMessaging::{
            EnumChildWindows, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
            GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
            GetWindowTextW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic,
            IsWindow, IsWindowVisible, IsZoomed, SW_RESTORE, SW_SHOWNORMAL, SWP_FRAMECHANGED,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
            SetForegroundWindow, SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, ShowWindow,
            SwitchToThisWindow, WINDOWPLACEMENT, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_CLIENTEDGE,
            WS_EX_DLGMODALFRAME, WS_EX_STATICEDGE, WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE,
            WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
        },
    },
    core::{BOOL, Interface, PCWSTR, PWSTR},
};

use crate::{
    boost::{GpuMeter, gpu_load},
    display::Bounds,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ProcessIdentity {
    pub pid: u32,
    pub created: u64,
}

impl ProcessIdentity {
    pub(crate) fn read(pid: u32) -> Option<Self> {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let identity = Self::from_handle(pid, process);
        let _ = unsafe { CloseHandle(process) };
        identity
    }

    pub(crate) fn from_handle(pid: u32, process: HANDLE) -> Option<Self> {
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }
            .ok()?;
        if exited.dwHighDateTime != 0 || exited.dwLowDateTime != 0 {
            return None;
        }
        Some(Self {
            pid,
            created: u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime),
        })
    }
}

/// The game family shared by cleanup and performance tuning. Remember verified
/// children so an exiting launcher does not orphan a still-running game.
#[derive(Clone, Default)]
pub(crate) struct Session {
    exe: Option<PathBuf>,
    handoff: Option<PathBuf>,
    manual_exe: Option<PathBuf>,
    job: Option<Arc<Job>>,
    known: Arc<Mutex<HashSet<ProcessIdentity>>>,
}

pub(crate) struct GameProcesses {
    /// The game itself: the exe that was started, the exe that actually runs
    /// (often another one, started by a launcher) and what they spawned.
    pub family: HashSet<ProcessIdentity>,
    /// The family plus the launchers that started it.
    pub protected: HashSet<ProcessIdentity>,
    pub window_owner: Option<ProcessIdentity>,
}

impl Session {
    pub(crate) fn new(
        exe: Option<PathBuf>,
        root: Option<ProcessIdentity>,
        job: Option<Arc<Job>>,
    ) -> Self {
        let handoff = exe.as_deref().and_then(unreal_launcher_target);
        Self {
            exe,
            handoff,
            manual_exe: None,
            job,
            known: Arc::new(Mutex::new(root.into_iter().collect())),
        }
    }

    pub(crate) fn with_manual_app(mut self, exe: PathBuf) -> Self {
        self.manual_exe = Some(exe);
        self
    }

    pub(crate) fn resolve(&self) -> GameProcesses {
        let own = unsafe { GetCurrentProcessId() };
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        // An empty Toolhelp snapshot is a failed read, not an empty machine.
        // Forgetting `known` here would drop the game until the next good read.
        let Some(processes) = verified_process_list(processes()) else {
            let snapshot = known.clone();
            drop(known);
            return self.remembered(&snapshot);
        };
        let job_pids = self.job.as_ref().and_then(|job| job.process_ids());
        let mut family = HashMap::new();
        for &(pid, _, ref name) in &processes {
            if pid == own {
                continue;
            }
            let paths = [
                self.exe.as_deref(),
                self.handoff.as_deref(),
                self.manual_exe.as_deref(),
            ];
            let matches_name = |exe: &&Path| {
                exe.file_name()
                    .is_some_and(|file| file.eq_ignore_ascii_case(name))
            };
            let matching_paths = paths.into_iter().flatten().filter(matches_name);
            let may_be_in_job =
                self.job.is_some() && job_pids.as_ref().is_none_or(|pids| pids.contains(&pid));
            if !may_be_in_job
                && matching_paths.clone().next().is_none()
                && !known.iter().any(|identity| identity.pid == pid)
            {
                continue;
            }
            let Ok(process) =
                (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
            else {
                continue;
            };
            let process = unsafe { windows::core::Owned::new(process) };
            let Some(identity) = ProcessIdentity::from_handle(pid, *process) else {
                continue;
            };
            if known.contains(&identity)
                || may_be_in_job
                    && self
                        .job
                        .as_ref()
                        .is_some_and(|job| job.contains_process(*process))
                || matching_paths.clone().next().is_some()
                    && process_path_from_handle(*process).is_some_and(|path| {
                        matching_paths.into_iter().any(|exe| same_path(&path, exe))
                    })
            {
                family.insert(pid, identity);
            }
        }
        expand_children(&mut family, &processes, ProcessIdentity::read);
        *known = family.values().copied().collect();

        let window_owner = self.owner_of(&family);

        // Protect verified ancestors (for example a store launcher), without
        // treating everything that launcher ever started as part of this game.
        let mut protected = family.clone();
        let parents: HashMap<_, _> = processes
            .iter()
            .map(|&(pid, parent, _)| (pid, parent))
            .collect();
        for identity in family.values() {
            let mut child = *identity;
            while let Some(parent) = parents
                .get(&child.pid)
                .copied()
                .filter(|&pid| pid != 0 && pid != own)
            {
                let Some(identity) =
                    ProcessIdentity::read(parent).filter(|parent| parent.created < child.created)
                else {
                    break;
                };
                if protected.contains_key(&parent) {
                    break;
                }
                protected.insert(parent, identity);
                child = identity;
            }
        }
        GameProcesses {
            family: family.into_values().collect(),
            protected: protected.into_values().collect(),
            window_owner,
        }
    }

    /// The last verified set, used when a process snapshot cannot be read.
    fn remembered(&self, known: &HashSet<ProcessIdentity>) -> GameProcesses {
        let family: HashMap<u32, ProcessIdentity> = known
            .iter()
            .copied()
            .map(|identity| (identity.pid, identity))
            .collect();
        let window_owner = self.owner_of(&family);
        let family: HashSet<_> = family.into_values().collect();
        GameProcesses {
            protected: family.clone(),
            family,
            window_owner,
        }
    }

    /// The game window among `family`, preferring the exe that actually runs.
    fn owner_of(&self, family: &HashMap<u32, ProcessIdentity>) -> Option<ProcessIdentity> {
        top_level_windows()
            .into_iter()
            .filter(|window| {
                family.contains_key(&window.pid)
                    && is_app_window(window.hwnd)
                    && !window_title(window.hwnd).is_empty()
                    && window.area > 0
            })
            .filter(|window| {
                self.handoff.is_none()
                    || !self.exe.as_deref().is_some_and(|exe| {
                        process_path(window.pid).is_some_and(|path| same_path(&path, exe))
                    })
            })
            .max_by_key(|window| {
                let path = process_path(window.pid);
                let exact = |exe: Option<&Path>| {
                    exe.is_some_and(|exe| path.as_deref().is_some_and(|path| same_path(path, exe)))
                };
                (
                    exact(self.manual_exe.as_deref()),
                    exact(self.handoff.as_deref()),
                    window.area,
                )
            })
            .and_then(|window| family.get(&window.pid).copied())
            .filter(|identity| ProcessIdentity::read(identity.pid) == Some(*identity))
    }
}

/// Toolhelp lists at least this process when the snapshot is readable.
fn verified_process_list(processes: Vec<(u32, u32, String)>) -> Option<Vec<(u32, u32, String)>> {
    bgd_logic::snapshot_if_listed(processes)
}

impl bgd_logic::Stamped for ProcessIdentity {
    fn created(&self) -> u64 {
        self.created
    }
}

fn expand_children(
    family: &mut HashMap<u32, ProcessIdentity>,
    processes: &[(u32, u32, String)],
    identify: impl FnMut(u32) -> Option<ProcessIdentity>,
) {
    let edges: Vec<(u32, u32)> = processes
        .iter()
        .map(|&(pid, parent, _)| (pid, parent))
        .collect();
    bgd_logic::expand_children(family, &edges, identify);
}

pub(crate) fn kept_families(keep: &[String]) -> HashSet<ProcessIdentity> {
    if keep.is_empty() {
        return HashSet::new();
    }
    let processes = processes();
    let mut family = HashMap::new();
    for &(pid, _, ref name) in &processes {
        let matches: Vec<_> = keep
            .iter()
            .map(Path::new)
            .filter(|path| {
                path.file_name()
                    .is_some_and(|file| file.eq_ignore_ascii_case(name))
            })
            .collect();
        if matches.is_empty() {
            continue;
        }
        let Some(identity) = ProcessIdentity::read(pid) else {
            continue;
        };
        if process_path(pid).is_some_and(|path| matches.iter().any(|kept| same_path(kept, &path)))
            && ProcessIdentity::read(pid) == Some(identity)
        {
            family.insert(pid, identity);
        }
    }
    expand_children(&mut family, &processes, ProcessIdentity::read);
    family.into_values().collect()
}

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const POLL_ATTEMPTS: u32 = 60;

/// Games can put their frame or old size back when loading a new scene.
const GUARD_INTERVAL: Duration = Duration::from_millis(500);
const STARTUP_GUARD_TIME: Duration = Duration::from_secs(60);
/// Stop retrying if this many consecutive attempts fail to hold the placement.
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
        clear_saved_frame();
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

    /// Writes the frame so a crash or a later Desktop Mode can still restore it.
    pub(crate) fn persist(&self, identity: ProcessIdentity) {
        let frame = bgd_logic::WindowFrame {
            pid: identity.pid,
            created: identity.created,
            style: self.style as i64,
            ex_style: self.ex_style as i64,
            show_cmd: self.placement.showCmd,
            flags: self.placement.flags.0,
            min_x: self.placement.ptMinPosition.x,
            min_y: self.placement.ptMinPosition.y,
            max_x: self.placement.ptMaxPosition.x,
            max_y: self.placement.ptMaxPosition.y,
            left: self.placement.rcNormalPosition.left,
            top: self.placement.rcNormalPosition.top,
            right: self.placement.rcNormalPosition.right,
            bottom: self.placement.rcNormalPosition.bottom,
            hwnd: Some(self.hwnd.0 as usize as u64),
        };
        let Some(path) = crate::gui::recovery_file(FRAME_FILE) else {
            crate::journal::error("Window frame: the recovery folder is unavailable.");
            return;
        };
        if let Err(error) = crate::gui::write_recovery(&path, &bgd_logic::format_frame(&frame)) {
            crate::journal::error(&format!("Window frame: {error}"));
        }
    }
}

const FRAME_FILE: &str = "window-frame.txt";

fn clear_saved_frame() {
    if let Some(path) = crate::gui::recovery_file(FRAME_FILE) {
        let _ = std::fs::remove_file(path);
    }
}

/// The frame written before a crash, if that process still has a window.
pub(crate) fn load_saved_frame() -> Option<Undo> {
    let path = crate::gui::recovery_file(FRAME_FILE)?;
    let text = std::fs::read_to_string(&path).ok()?;
    let frame = bgd_logic::parse_frame(&text)?;
    let identity = ProcessIdentity {
        pid: frame.pid,
        created: frame.created,
    };
    if ProcessIdentity::read(frame.pid) != Some(identity) {
        clear_saved_frame();
        return None;
    }
    let windows: Vec<bgd_logic::WindowInfo> = top_level_windows()
        .into_iter()
        .map(|window| bgd_logic::WindowInfo {
            hwnd: window.hwnd.0 as usize as u64,
            pid: window.pid,
            app: is_app_window(window.hwnd),
            area: window.area,
        })
        .collect();
    let hwnd = bgd_logic::frame_window(frame.hwnd, frame.pid, &windows)
        .and_then(|hwnd| usize::try_from(hwnd).ok())
        .map(|hwnd| HWND(hwnd as *mut c_void))?;
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        flags: windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT_FLAGS(frame.flags),
        showCmd: frame.show_cmd,
        ..Default::default()
    };
    placement.ptMinPosition = windows::Win32::Foundation::POINT {
        x: frame.min_x,
        y: frame.min_y,
    };
    placement.ptMaxPosition = windows::Win32::Foundation::POINT {
        x: frame.max_x,
        y: frame.max_y,
    };
    placement.rcNormalPosition = RECT {
        left: frame.left,
        top: frame.top,
        right: frame.right,
        bottom: frame.bottom,
    };
    Some(Undo {
        hwnd,
        style: frame.style as isize,
        ex_style: frame.ex_style as isize,
        placement,
    })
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

    fn contains(&self, pid: u32) -> bool {
        let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return false;
        };
        let member = self.contains_process(process);
        let _ = unsafe { CloseHandle(process) };
        member
    }

    fn contains_process(&self, process: HANDLE) -> bool {
        let mut member = BOOL::default();
        unsafe { IsProcessInJob(process, Some(self.handle()), &mut member) }.is_ok()
            && member.as_bool()
    }

    fn process_ids(&self) -> Option<HashSet<u32>> {
        const HEADER: usize =
            offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
        let mut words = vec![0_usize; HEADER + 16];
        loop {
            let size = u32::try_from(size_of_val(words.as_slice())).ok()?;
            let result = unsafe {
                QueryInformationJobObject(
                    Some(self.handle()),
                    JobObjectBasicProcessIdList,
                    words.as_mut_ptr().cast(),
                    size,
                    None,
                )
            };
            // The job API supplies a header and a variable-length, pointer-aligned PID list.
            let header = unsafe { &*words.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
            match result {
                Ok(()) => {
                    if header.NumberOfAssignedProcesses > header.NumberOfProcessIdsInList {
                        return None;
                    }
                    let count = header.NumberOfProcessIdsInList as usize;
                    return Some(
                        words
                            .get(HEADER..HEADER + count)?
                            .iter()
                            .map(|&pid| pid as u32)
                            .collect(),
                    );
                }
                Err(error)
                    if error.code() == ERROR_MORE_DATA.to_hresult() && words.len() < 4096 =>
                {
                    let required = (header.NumberOfAssignedProcesses as usize).min(4096);
                    words.resize((words.len() * 2).max(HEADER + required), 0);
                }
                Err(_) => return None,
            }
        }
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
    pub(crate) root: Option<ProcessIdentity>,
    /// The app was already running and was adopted rather than launched.
    pub adopted: bool,
    pub undo: Option<Undo>,
    /// Set for a launched game, so processes it hands off to are followed too.
    pub job: Option<Arc<Job>>,
    /// Something the user should know, e.g. the window could not be placed.
    pub warning: Option<String>,
}

#[derive(Clone, Copy)]
pub struct WindowTarget {
    pub bounds: Bounds,
    /// A software screen area should hold the game through later scene changes.
    pub keep_in_area: bool,
}

/// Adopts `exe` if it is already running, otherwise launches it. When `target` is
/// given the window is made borderless on that rectangle.
pub fn start(exe: &Path, target: Option<WindowTarget>) -> Result<Started, String> {
    let placement_id = PLACEMENT.fetch_add(1, Ordering::SeqCst) + 1;
    let handoff = unreal_launcher_target(exe);
    let running = handoff.as_deref().and_then(running_instance);
    if let Some(window) = running.or_else(|| running_instance(exe)) {
        let (undo, warning) = match target {
            Some(target) => {
                let undo = Undo::capture(window.hwnd);
                let warning = place(&window, target, placement_id).err().map(warn);
                (Some(undo), warning)
            }
            None => {
                bring_to_front(window.hwnd);
                (None, None)
            }
        };
        return Ok(Started {
            pid: window.pid,
            root: ProcessIdentity::read(window.pid),
            adopted: true,
            undo,
            job: None,
            warning,
        });
    }
    // Running with no visible window (still loading, in the tray, on another
    // desktop): follow it rather than start a second copy, and place its window
    // once one shows up.
    if let Some(pid) = handoff
        .as_deref()
        .and_then(running_root)
        .or_else(|| running_root(exe))
    {
        if let Some(target) = target {
            let exe = exe.to_path_buf();
            thread::spawn(move || {
                place_window(pid, &exe, handoff.as_deref(), None, target, placement_id);
            });
        }
        return Ok(Started {
            pid,
            root: ProcessIdentity::read(pid),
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
    if let Some(target) = target.filter(|target| target.keep_in_area)
        && (handoff.is_some() || is_unreal_shipping_exe(exe))
    {
        command.args(windowed_launch_args(target.bounds));
    }
    let child = command
        .spawn()
        .map_err(|error| format!("Could not start {}: {error}", exe.display()))?;
    let pid = child.id();
    // Joined just after spawn. CREATE_SUSPENDED would close the gap before the
    // join, but it is deliberately not used: the gap is microseconds, while the
    // new process is still in loader start-up and cannot have started children,
    // and a game created suspended is the pattern anti-cheat drivers (EAC,
    // BattlEye, Vanguard) watch for as code injection, so it risks a kick or ban
    // for no practical gain.
    let job = Job::create()
        .filter(|job| job.assign(&child).is_ok())
        .map(Arc::new);
    if let Some(target) = target {
        let exe = exe.to_path_buf();
        let job = job.clone();
        thread::spawn(move || {
            place_window(
                pid,
                &exe,
                handoff.as_deref(),
                job.as_deref(),
                target,
                placement_id,
            );
        });
    }
    Ok(Started {
        pid,
        root: ProcessIdentity::from_handle(pid, HANDLE(child.as_raw_handle())),
        adopted: false,
        undo: None,
        job,
        warning: None,
    })
}

/// What running a launcher shortcut came to.
#[derive(Debug)]
pub enum ShortcutEvent {
    /// The game that is running, or that appeared after the shortcut ran.
    Game(PathBuf),
    Failed(String),
}

/// Programs a shortcut passes through on the way to the game: launchers and
/// terminals outside the Windows folder (cmd, scripts and the shell live inside it).
const LAUNCHER_PROCESSES: [&str; 16] = [
    "battle.net.exe",
    "ealauncher.exe",
    "eadesktop.exe",
    "epicgameslauncher.exe",
    "epicwebhelper.exe",
    "galaxyclient.exe",
    "gameoverlayui.exe",
    "openconsole.exe",
    "pwsh.exe",
    "steam.exe",
    "steamerrorreporter.exe",
    "steamservice.exe",
    "steamwebhelper.exe",
    "ubisoftconnect.exe",
    "upc.exe",
    "windowsterminal.exe",
];

/// Smaller windows are splash screens, login boxes and dialogs, not the game.
const MIN_GAME_AREA: i64 = 640 * 360;
/// Account switches and first-run updates make a launcher slow; this is the ceiling.
const SHORTCUT_TIMEOUT: Duration = Duration::from_secs(300);

pub fn is_shortcut(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
}

fn is_launcher(exe: &Path) -> bool {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    bgd_logic::is_inside_dir(&exe.to_string_lossy(), &root)
        || exe.file_name().is_some_and(|name| {
            LAUNCHER_PROCESSES.contains(&name.to_string_lossy().to_lowercase().as_str())
        })
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// Where a shortcut points, or `None` when that is not a file (a Store app).
fn shortcut_target(lnk: &Path) -> Result<Option<PathBuf>, String> {
    let fail = |error: windows::core::Error| format!("Shortcut {}: {error}", lnk.display());
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.map_err(fail)?;
    let file: IPersistFile = link.cast().map_err(fail)?;
    unsafe { file.Load(PCWSTR(wide(lnk).as_ptr()), STGM_READ) }.map_err(fail)?;
    let mut buffer = [0_u16; 1024];
    // A target the shell cannot express as a path leaves the buffer empty.
    let _ = unsafe { link.GetPath(&mut buffer, std::ptr::null_mut(), 0) };
    let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
    Ok((len > 0).then(|| PathBuf::from(OsString::from_wide(&buffer[..len]))))
}

/// Opens `path` the way a double click does, so a shortcut keeps its arguments,
/// working folder and window state.
fn shell_open(path: &Path) -> Result<(), String> {
    let file = wide(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|error| format!("Could not run {}: {error}", path.display()))
}

/// Each program that opened a window after `launched` (a FILETIME) with the area of
/// its biggest one. Launchers, shells and windows too small for a game are skipped.
fn new_windows(launched: u64) -> Vec<(PathBuf, i64)> {
    let own = unsafe { GetCurrentProcessId() };
    let mut programs: Vec<(PathBuf, i64)> = Vec::new();
    let windows = top_level_windows().into_iter().filter(|window| {
        window.pid != own && window.area >= MIN_GAME_AREA && is_app_window(window.hwnd)
    });
    for window in windows {
        let Some(created) = ProcessIdentity::read(window.pid).map(|process| process.created) else {
            continue;
        };
        let Some(exe) = process_path(window.pid).filter(|exe| !is_launcher(exe)) else {
            continue;
        };
        if created < launched {
            continue;
        }
        match programs
            .iter_mut()
            .find(|(known, _)| same_path(known, &exe))
        {
            Some(program) => program.1 = program.1.max(window.area),
            None => programs.push((exe, window.area)),
        }
    }
    programs
}

/// A program with a game-sized window, and how hard it has worked since it opened.
#[derive(Clone, Debug)]
struct Candidate {
    exe: PathBuf,
    area: i64,
    /// One-second readings of its activity so far.
    polls: u32,
    /// Those readings added up: processor use (one core is 100) plus graphics-card use.
    busy: f64,
}

/// The game among the programs that have a window now: the one we already expect,
/// else the one that clearly works hardest (a game keeps the processor and the
/// graphics card busy; an add-on, a launcher's window or a splash screen does not).
/// `None` means keep watching.
fn choose(candidates: &[Candidate], expected: &[PathBuf]) -> Option<usize> {
    let busy = candidates
        .iter()
        .map(|candidate| bgd_logic::BusyWindow {
            polls: candidate.polls,
            busy: candidate.busy,
            area: candidate.area,
            expected: expected.iter().any(|exe| same_path(exe, &candidate.exe)),
        })
        .collect::<Vec<_>>();
    bgd_logic::choose_busy(&busy)
}

/// Rates the programs that open windows after a shortcut ran.
struct Watcher {
    launched: u64,
    gpu: Option<GpuMeter>,
    seen: Vec<Candidate>,
    /// Processor time of each pid at the previous poll (100 ns units).
    cpu: HashMap<u32, u64>,
    at: Instant,
}

/// Processor time a process has used, kernel and user, in 100 ns units.
fn cpu_ticks(pid: u32) -> Option<u64> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    let read =
        unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
    let _ = unsafe { CloseHandle(process) };
    read.ok()?;
    let ticks =
        |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Some(ticks(kernel) + ticks(user))
}

impl Watcher {
    fn new(launched: u64) -> Self {
        Self {
            launched,
            // ponytail: without graphics-card counters only processor use is compared.
            gpu: GpuMeter::open(),
            seen: Vec::new(),
            cpu: HashMap::new(),
            at: Instant::now(),
        }
    }

    /// Reads every new window and its program's activity since the last poll; the
    /// game once it stands out.
    fn poll(&mut self, expected: &[PathBuf]) -> Option<PathBuf> {
        let gpu = self
            .gpu
            .as_ref()
            .map(|meter| gpu_load(&meter.read()))
            .unwrap_or_default();
        let seconds = self.at.elapsed().as_secs_f64().max(0.001);
        self.at = Instant::now();
        let mut cpu = HashMap::new();
        let mut current = Vec::new();
        for (exe, area) in new_windows(self.launched) {
            // Helper processes count: a game spreads its work over several.
            let (mut busy, mut measured) = (0.0, false);
            for (pid, _) in copies(&exe) {
                let Some(ticks) = cpu_ticks(pid) else {
                    continue;
                };
                cpu.insert(pid, ticks);
                if let Some(before) = self.cpu.get(&pid) {
                    measured = true;
                    busy += ticks.saturating_sub(*before) as f64 / 1e7 / seconds * 100.0
                        + gpu.get(&pid).copied().unwrap_or(0.0);
                }
            }
            let index = self
                .seen
                .iter()
                .position(|candidate| same_path(&candidate.exe, &exe))
                .unwrap_or_else(|| {
                    self.seen.push(Candidate {
                        exe,
                        area,
                        polls: 0,
                        busy: 0.0,
                    });
                    self.seen.len() - 1
                });
            let candidate = &mut self.seen[index];
            candidate.area = area;
            if measured {
                candidate.polls += 1;
                candidate.busy += busy;
            }
            current.push(candidate.clone());
        }
        self.cpu = cpu;
        choose(&current, expected).map(|index| current.swap_remove(index).exe)
    }
}

fn run_shortcut(
    lnk: &Path,
    remembered: Option<PathBuf>,
    placement_id: u32,
) -> Option<ShortcutEvent> {
    let failed = |message: String| Some(ShortcutEvent::Failed(message));
    if !lnk.is_file() {
        return failed(format!("The shortcut {} was not found.", lnk.display()));
    }
    let target = match shortcut_target(lnk) {
        Ok(target) => target,
        Err(error) => return failed(error),
    };
    if let Some(missing) = target.as_ref().filter(|target| !target.exists()) {
        return failed(format!(
            "The shortcut {} points to {}, which does not exist.",
            lnk.display(),
            missing.display()
        ));
    }
    // The game this shortcut led to last time, or the shortcut's own target when
    // that is the game itself.
    let expected = remembered
        .into_iter()
        .chain(target.filter(|target| !is_launcher(target)))
        .collect::<Vec<_>>();
    // Never start a second copy of a game that is already up.
    if let Some(running) = expected.iter().find(|exe| !copies(exe).is_empty()) {
        return Some(ShortcutEvent::Game(running.clone()));
    }

    let now = unsafe { GetSystemTimeAsFileTime() };
    let launched = u64::from(now.dwHighDateTime) << 32 | u64::from(now.dwLowDateTime);
    if let Err(error) = shell_open(lnk) {
        return failed(error);
    }
    // ponytail: the game is the new program that works hardest (processor plus
    // graphics card) among those with a window, so an add-on that sits idle loses;
    // a lone add-on that stays busy for about 20 seconds before the game's window
    // opens would win, and "Forget" in the profile clears a wrong memory.
    let mut watcher = Watcher::new(launched);
    let deadline = Instant::now() + SHORTCUT_TIMEOUT;
    while Instant::now() < deadline {
        thread::sleep(POLL_INTERVAL);
        if PLACEMENT.load(Ordering::SeqCst) != placement_id {
            return None;
        }
        if let Some(game) = watcher.poll(&expected) {
            return Some(ShortcutEvent::Game(game));
        }
    }
    failed(format!(
        "No game window appeared within {} minutes of running {}. If the game was already open, \
         pick it from the open apps once.",
        SHORTCUT_TIMEOUT.as_secs() / 60,
        lnk.display()
    ))
}

/// Runs the launcher shortcut `lnk` and reports, through `report`, the game it
/// leads to. The game is not a child of the shortcut (a Steam account switch, a
/// launcher, a `start` stub), so the windows that open afterwards are watched.
/// `remembered` is the game a previous run found. Stopped by `stop_guarding`.
pub fn launch_shortcut(
    lnk: PathBuf,
    remembered: Option<PathBuf>,
    report: impl FnOnce(ShortcutEvent) + Send + 'static,
) {
    let placement_id = PLACEMENT.fetch_add(1, Ordering::SeqCst) + 1;
    thread::spawn(move || {
        // The shell needs a single-threaded apartment; RPC_E_CHANGED_MODE needs no undo.
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let event = run_shortcut(&lnk, remembered, placement_id);
        if com {
            unsafe { CoUninitialize() };
        }
        if let Some(event) = event {
            report(event);
        }
    });
}

/// Resolves the shipping executable next to a standard Unreal root launcher.
fn unreal_launcher_target(exe: &Path) -> Option<PathBuf> {
    let stem = exe.file_stem()?.to_str()?;
    let dir = exe.parent()?;
    let shipping = dir
        .join(stem)
        .join("Binaries")
        .join("Win64")
        .join(format!("{stem}-Win64-Shipping.exe"));
    shipping.is_file().then_some(shipping)
}

fn is_unreal_shipping_exe(exe: &Path) -> bool {
    exe.file_stem().is_some_and(|stem| {
        stem.to_string_lossy()
            .to_ascii_lowercase()
            .ends_with("-win64-shipping")
    }) && exe
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case("Win64"))
        && exe
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("Binaries"))
}

fn windowed_launch_args(bounds: Bounds) -> [String; 4] {
    [
        "-windowed".to_owned(),
        "-ForceRes".to_owned(),
        format!("-ResX={}", bounds.width),
        format!("-ResY={}", bounds.height),
    ]
}

/// Calls `on_exit` once process `pid` (and, with a `job`, everything it started)
/// has been running at least `grace` and quits.
pub fn watch(
    pid: u32,
    job: Option<Arc<Job>>,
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
    pub(crate) cloaked: bool,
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
    let path = process_path_from_handle(process);
    let _ = unsafe { CloseHandle(process) };
    path
}

pub(crate) fn process_path_from_handle(process: HANDLE) -> Option<PathBuf> {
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

fn place_window(
    pid: u32,
    exe: &Path,
    shipping: Option<&Path>,
    job: Option<&Job>,
    target: WindowTarget,
    placement_id: u32,
) {
    let mut previous = None;
    for _ in 0..POLL_ATTEMPTS {
        thread::sleep(POLL_INTERVAL);
        if PLACEMENT.load(Ordering::SeqCst) != placement_id {
            return;
        }
        let found = shipping
            .and_then(running_instance)
            .or_else(|| find_window(pid, job))
            .or_else(|| running_instance(exe));
        // Wait for the same window on two consecutive polls before placing it.
        let identity = found.as_ref().map(|window| (window.hwnd, window.pid));
        if let Some(window) = found
            && identity == previous
        {
            let _ = place(&window, target, placement_id);
            return;
        }
        previous = identity;
    }
}

fn find_window(pid: u32, job: Option<&Job>) -> Option<Window> {
    let mut members = HashMap::new();
    top_level_windows()
        .into_iter()
        .filter(|window| {
            window.pid == pid
                || job.is_some_and(|job| {
                    *members
                        .entry(window.pid)
                        .or_insert_with(|| job.contains(window.pid))
                })
        })
        .max_by_key(|window| (is_app_window(window.hwnd), window.area))
}

/// Makes a window borderless, raises it and keeps it in the target area.
fn place(window: &Window, target: WindowTarget, placement_id: u32) -> windows::core::Result<()> {
    if PLACEMENT.load(Ordering::SeqCst) != placement_id {
        return Ok(());
    }
    let placed = make_borderless(window.hwnd, target.bounds);
    bring_to_front(window.hwnd);
    if placed.is_ok() {
        guard(window, target, placement_id);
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

/// Keeps a software screen area for the session. A minimized window is left alone.
fn guard(window: &Window, target: WindowTarget, placement_id: u32) {
    // HWND is not Send; the raw value is.
    let raw = window.hwnd.0 as isize;
    let pid = window.pid;
    thread::spawn(move || {
        let hwnd = HWND(raw as *mut c_void);
        let started = Instant::now();
        let mut fixes = 0;
        while target.keep_in_area || started.elapsed() < STARTUP_GUARD_TIME {
            thread::sleep(GUARD_INTERVAL);
            if PLACEMENT.load(Ordering::SeqCst) != placement_id {
                return;
            }
            let mut owner = 0;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
            if owner != pid {
                return;
            }
            let mut rect = RECT::default();
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
            if unsafe { IsIconic(hwnd) }.as_bool()
                || unsafe { GetWindowRect(hwnd, &mut rect) }.is_err()
            {
                continue;
            }
            if is_placed(style, rect, target.bounds) {
                fixes = 0;
                continue;
            }
            if fixes == GUARD_FIXES {
                return;
            }
            fixes += 1;
            let _ = make_borderless(hwnd, target.bounds);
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
            None,
            bounds.x,
            bounds.y,
            bounds.width as i32,
            bounds.height as i32,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOZORDER,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    /// Writes a shortcut the way Explorer does. COM stays initialized on the test thread.
    fn make_shortcut(lnk: &Path, target: &Path, arguments: &str) {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.unwrap();
        unsafe {
            link.SetPath(PCWSTR(wide(target).as_ptr())).unwrap();
            link.SetArguments(PCWSTR(wide(Path::new(arguments)).as_ptr()))
                .unwrap();
            let file: IPersistFile = link.cast().unwrap();
            file.Save(PCWSTR(wide(lnk).as_ptr()), true).unwrap();
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bg-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_game_is_the_expected_exe_or_the_program_that_works_hardest() {
        let program = |exe: &str, polls: u32, mean: f64| Candidate {
            exe: PathBuf::from(exe),
            area: 1,
            polls,
            busy: mean * f64::from(polls),
        };
        let addon = |polls, mean| program(r"C:\mx\addon.exe", polls, mean);
        let game = |polls, mean| program(r"C:\mx\mxbikes.exe", polls, mean);
        let pick = |candidates: &[Candidate], expected: &[&str]| {
            let expected = expected.iter().map(PathBuf::from).collect::<Vec<_>>();
            choose(candidates, &expected)
        };

        // The busy game beats an idle add-on that opened first (and is bigger).
        let mut big_addon = addon(9, 1.0);
        big_addon.area = 99;
        assert_eq!(pick(&[big_addon, game(6, 40.0)], &[]), Some(1));
        // A window with no measurements yet holds the decision back.
        assert_eq!(pick(&[addon(9, 30.0), game(1, 90.0)], &[]), None);
        // A close race waits, then the busiest is taken.
        assert_eq!(pick(&[addon(9, 30.0), game(9, 40.0)], &[]), None);
        assert_eq!(pick(&[addon(45, 30.0), game(45, 40.0)], &[]), Some(1));
        // A lone window waits in case the game is still on its way.
        assert_eq!(pick(&[addon(19, 30.0)], &[]), None);
        assert_eq!(pick(&[addon(20, 30.0)], &[]), Some(0));
        // An idle lone window is only taken at the end.
        assert_eq!(pick(&[game(30, 1.0)], &[]), None);
        assert_eq!(pick(&[game(45, 1.0)], &[]), Some(0));
        // The remembered game wins at once, idle or not, whatever else is busy.
        let remembered = [r"C:\MX\MXBikes.exe"];
        assert_eq!(pick(&[addon(9, 90.0), game(1, 0.0)], &remembered), Some(1));
        assert_eq!(pick(&[game(0, 0.0)], &remembered), None);
        assert_eq!(pick(&[], &remembered), None);
    }

    #[test]
    fn a_shortcut_is_read_back_and_a_missing_one_is_reported() {
        let dir = temp_dir("shortcut");
        let (lnk, cmd) = (
            dir.join("MX Bikes.LNK"),
            Path::new(r"C:\Windows\System32\cmd.exe"),
        );
        make_shortcut(&lnk, cmd, r#"/c start "" /min "C:\x\Launch.cmd""#);
        let target = shortcut_target(&lnk).unwrap().unwrap();
        let missing = run_shortcut(&dir.join("gone.lnk"), None, 0);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(same_path(&target, cmd));
        assert!(is_shortcut(&lnk) && !is_shortcut(cmd));
        // cmd is the stub, never the game; a Steam helper is a launcher too.
        assert!(is_launcher(cmd) && is_launcher(Path::new(r"D:\Steam\steamwebhelper.exe")));
        assert!(!is_launcher(Path::new(r"D:\Steam\mxbikes.exe")));
        assert!(matches!(missing, Some(ShortcutEvent::Failed(_))));
    }

    /// End to end like MX Bikes.lnk: shortcut -> `cmd /c start /min` -> two programs
    /// (copies of PowerShell standing in for an add-on and the game) that open a
    /// window each. The add-on opens first, is bigger and sits idle; the game
    /// works. Run with `cargo test -- --ignored`.
    #[test]
    #[ignore = "opens windows"]
    fn a_shortcut_leads_to_the_busy_game_not_the_idle_addon() {
        let dir = temp_dir("lead");
        let power = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
        let (lnk, addon, game) = (
            dir.join("Game.lnk"),
            dir.join("bgtest-addon.exe"),
            dir.join("bgtest-game.exe"),
        );
        let window = |name: &str, size: u32, work: &str| {
            let script = dir.join(format!("{name}.ps1"));
            std::fs::write(
                &script,
                format!(
                    "Add-Type -AssemblyName System.Windows.Forms; Start-Sleep 2; \
                     $f = New-Object Windows.Forms.Form; $f.Width = {size}; $f.Height = {size}; \
                     {work}[Windows.Forms.Application]::Run($f)"
                ),
            )
            .unwrap();
            script
        };
        for exe in [&addon, &game] {
            std::fs::copy(power, exe).unwrap();
        }
        let addon_script = window("addon", 900, "");
        let game_script = window(
            "game",
            700,
            "$f.Add_Shown({ while ($true) { [Windows.Forms.Application]::DoEvents(); \
             $null = 1..2000 | % { $_ * $_ } } }); ",
        );
        let start = |exe: &Path, script: &Path| {
            format!(
                r#"start "" /min "{}" -NoProfile -WindowStyle Hidden -File "{}""#,
                exe.display(),
                script.display()
            )
        };
        make_shortcut(
            &lnk,
            Path::new(r"C:\Windows\System32\cmd.exe"),
            &format!(
                "/c {} & {}",
                start(&addon, &addon_script),
                start(&game, &game_script)
            ),
        );
        let id = PLACEMENT.fetch_add(1, Ordering::SeqCst) + 1;
        let event = run_shortcut(&lnk, None, id);
        for name in ["bgtest-addon.exe", "bgtest-game.exe"] {
            let _ = Command::new("taskkill").args(["/F", "/IM", name]).output();
        }
        thread::sleep(Duration::from_millis(500));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            matches!(&event, Some(ShortcutEvent::Game(found)) if same_path(found, &game)),
            "{event:?}"
        );
    }

    #[test]
    fn game_ancestry_covers_late_children_but_rejects_a_reused_parent_pid() {
        let identity = |pid, created| ProcessIdentity { pid, created };
        let mut family = HashMap::from([(10, identity(10, 30))]);
        let processes = [
            (13, 12, String::new()),
            (12, 10, String::new()),
            (11, 10, String::new()),
            (14, 10, String::new()),
            (20, 2, String::new()),
        ];
        let all = HashMap::from([
            (11, identity(11, 20)),
            (12, identity(12, 40)),
            (13, identity(13, 50)),
            (14, identity(14, 30)),
            (20, identity(20, 60)),
        ]);
        expand_children(&mut family, &processes, |pid| all.get(&pid).copied());
        assert_eq!(
            family.keys().copied().collect::<HashSet<_>>(),
            HashSet::from([10, 12, 13, 14])
        );
    }

    #[test]
    fn an_empty_process_snapshot_is_not_a_list_of_processes() {
        assert!(verified_process_list(Vec::new()).is_none());
        let listed = verified_process_list(vec![(4, 0, "game.exe".to_owned())]).unwrap();
        assert_eq!(listed, [(4, 0, "game.exe".to_owned())]);
    }

    #[test]
    fn unreal_launch_requests_the_screen_area_in_windowed_mode() {
        let bounds = Bounds {
            x: -3000,
            y: 0,
            width: 2560,
            height: 1440,
        };
        assert_eq!(
            windowed_launch_args(bounds),
            ["-windowed", "-ForceRes", "-ResX=2560", "-ResY=1440"]
        );
    }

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
        let identity = ProcessIdentity::read(running.id()).unwrap();
        let session = Session::new(Some(exe), None, None);
        assert!(session.resolve().protected.contains(&identity));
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
            .args([
                "/c",
                "ping -n 2 127.0.0.1 > nul & start /b ping -n 5 127.0.0.1 > nul",
            ])
            .spawn()
            .unwrap();
        let job = Job::create()
            .filter(|job| job.assign(&stub).is_ok())
            .unwrap();
        assert!(!job.contains(std::process::id()));
        let (sender, receiver) = mpsc::channel();
        let job = Arc::new(job);
        let placement_job = job.clone();
        watch(stub.id(), Some(job), Duration::ZERO, move || {
            let _ = sender.send(());
        })
        .unwrap();
        stub.wait().unwrap();
        assert!(
            processes()
                .into_iter()
                .any(|(pid, parent, _)| { parent == stub.id() && placement_job.contains(pid) })
        );
        let session = Session::new(None, None, Some(placement_job));
        assert!(session.resolve().protected.iter().any(|identity| {
            processes()
                .iter()
                .any(|&(pid, parent, _)| pid == identity.pid && parent == stub.id())
        }));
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

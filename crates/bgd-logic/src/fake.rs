//! A scripted desktop for tests: its windows and processes change as fake time
//! passes, and placing or launching changes them the way Windows would.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    Rect,
    desktop::{Desktop, TopWindow, same_path},
    model::Bounds,
    shortcut::ShortcutHost,
};

#[derive(Clone, Debug)]
pub struct FakeWindow {
    pub hwnd: u32,
    pub pid: u32,
    pub rect: Rect,
    pub app: bool,
    pub title: bool,
    pub minimized: bool,
    pub chromeless: bool,
}

pub fn window(hwnd: u32, pid: u32, width: i32, height: i32) -> FakeWindow {
    FakeWindow {
        hwnd,
        pid,
        rect: Rect {
            left: 100,
            top: 100,
            right: 100 + width,
            bottom: 100 + height,
        },
        app: true,
        title: true,
        minimized: false,
        chromeless: false,
    }
}

/// What the script may change as time passes.
#[derive(Default)]
pub struct World {
    pub windows: Vec<FakeWindow>,
    /// Running processes and the processor time they have used (100 ns units).
    pub cpu: HashMap<u32, u64>,
    /// Graphics-card use by pid, percent.
    pub gpu: HashMap<u32, f64>,
}

pub type Script = Box<dyn Fn(Duration, &mut World)>;

pub struct Fake {
    pub now: Cell<Duration>,
    pub world: RefCell<World>,
    pub paths: HashMap<u32, &'static str>,
    /// Process creation times, FILETIME units on the fake clock.
    pub created: HashMap<u32, u64>,
    pub script: Script,
    pub refuse_moves: bool,
    pub moves: Cell<u32>,
    pub raised: RefCell<Vec<u32>>,
    pub files: Vec<&'static str>,
    pub target: Result<Option<&'static str>, String>,
    pub open_error: Option<String>,
    pub opened: Cell<u32>,
}

/// Seconds on the fake clock as FILETIME units.
pub fn filetime(seconds: u64) -> u64 {
    seconds * 10_000_000
}

impl Fake {
    pub fn new(paths: &[(u32, &'static str)], script: Script) -> Self {
        Self {
            now: Cell::new(Duration::ZERO),
            world: RefCell::new(World::default()),
            paths: paths.iter().copied().collect(),
            created: HashMap::new(),
            script,
            refuse_moves: false,
            moves: Cell::new(0),
            raised: RefCell::new(Vec::new()),
            files: Vec::new(),
            target: Ok(None),
            open_error: None,
            opened: Cell::new(0),
        }
    }

    pub fn with(&self, hwnd: u32, change: impl FnOnce(&mut FakeWindow)) {
        if let Some(window) = self
            .world
            .borrow_mut()
            .windows
            .iter_mut()
            .find(|w| w.hwnd == hwnd)
        {
            change(window);
        }
    }

    pub fn get(&self, hwnd: u32) -> Option<FakeWindow> {
        self.world
            .borrow()
            .windows
            .iter()
            .find(|w| w.hwnd == hwnd)
            .cloned()
    }
}

impl Desktop for Fake {
    type Window = u32;
    type Error = &'static str;

    fn top_level_windows(&self) -> Vec<TopWindow<u32>> {
        self.world
            .borrow()
            .windows
            .iter()
            .map(|w| TopWindow {
                hwnd: w.hwnd,
                pid: w.pid,
                area: i64::from(w.rect.right - w.rect.left) * i64::from(w.rect.bottom - w.rect.top),
            })
            .collect()
    }
    fn is_app_window(&self, hwnd: u32) -> bool {
        self.get(hwnd).is_some_and(|w| w.app)
    }
    fn has_title(&self, hwnd: u32) -> bool {
        self.get(hwnd).is_some_and(|w| w.title)
    }
    fn window_pid(&self, hwnd: u32) -> u32 {
        self.get(hwnd).map_or(0, |w| w.pid)
    }
    fn process_path(&self, pid: u32) -> Option<PathBuf> {
        self.paths.get(&pid).map(PathBuf::from)
    }
    fn is_minimized(&self, hwnd: u32) -> bool {
        self.get(hwnd).is_some_and(|w| w.minimized)
    }
    fn window_rect(&self, hwnd: u32) -> Option<Rect> {
        self.get(hwnd).map(|w| w.rect)
    }
    fn is_chromeless(&self, hwnd: u32) -> bool {
        self.get(hwnd).is_some_and(|w| w.chromeless)
    }
    fn make_borderless(&self, hwnd: u32, bounds: Bounds) -> Result<(), &'static str> {
        self.moves.set(self.moves.get() + 1);
        if self.refuse_moves {
            return Err("access denied");
        }
        self.with(hwnd, |w| {
            w.chromeless = true;
            w.minimized = false;
            w.rect = Rect {
                left: bounds.x,
                top: bounds.y,
                right: bounds.x + bounds.width as i32,
                bottom: bounds.y + bounds.height as i32,
            };
        });
        Ok(())
    }
    fn bring_to_front(&self, hwnd: u32) {
        self.raised.borrow_mut().push(hwnd);
    }
    fn sleep(&self, duration: Duration) {
        let now = self.now.get() + duration;
        self.now.set(now);
        (self.script)(now, &mut self.world.borrow_mut());
    }
    fn elapsed(&self) -> Duration {
        self.now.get()
    }
}

impl ShortcutHost for Fake {
    fn own_pid(&self) -> u32 {
        1
    }
    fn process_created(&self, pid: u32) -> Option<u64> {
        self.created.get(&pid).copied()
    }
    fn copies(&self, exe: &Path) -> Vec<u32> {
        let world = self.world.borrow();
        let mut pids: Vec<u32> = self
            .paths
            .iter()
            .filter(|&(pid, path)| world.cpu.contains_key(pid) && same_path(Path::new(path), exe))
            .map(|(&pid, _)| pid)
            .collect();
        pids.sort_unstable();
        pids
    }
    fn cpu_ticks(&self, pid: u32) -> Option<u64> {
        self.world.borrow().cpu.get(&pid).copied()
    }
    fn gpu_load(&self) -> HashMap<u32, f64> {
        self.world.borrow().gpu.clone()
    }
    fn system_time(&self) -> u64 {
        (self.now.get().as_nanos() / 100) as u64
    }
    fn is_file(&self, path: &Path) -> bool {
        self.files
            .iter()
            .any(|file| same_path(Path::new(file), path))
    }
    fn shortcut_target(&self, _lnk: &Path) -> Result<Option<PathBuf>, String> {
        self.target.clone().map(|target| target.map(PathBuf::from))
    }
    fn shell_open(&self, _lnk: &Path) -> Result<(), String> {
        self.opened.set(self.opened.get() + 1);
        self.open_error.clone().map_or(Ok(()), Err)
    }
    fn system_root(&self) -> String {
        r"C:\Windows".to_owned()
    }
}

//! The window and process calls that following and placing a game make, behind
//! a trait. The desktop crate implements it with Win32; the tests here use a
//! scripted fake, so launcher hand-off and window placement run on any host.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{Rect, model::Bounds};

/// A visible, uncloaked top-level window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopWindow<W> {
    pub hwnd: W,
    pub pid: u32,
    /// Width times height; a minimized window counts by where it returns to.
    pub area: i64,
}

pub trait Desktop {
    type Window: Copy + PartialEq;
    type Error;
    /// Visible, uncloaked top-level windows.
    fn top_level_windows(&self) -> Vec<TopWindow<Self::Window>>;
    /// Unowned and not a tool palette.
    fn is_app_window(&self, window: Self::Window) -> bool;
    fn has_title(&self, window: Self::Window) -> bool;
    /// The owning process; 0 once the window is gone.
    fn window_pid(&self, window: Self::Window) -> u32;
    fn process_path(&self, pid: u32) -> Option<PathBuf>;
    fn is_minimized(&self, window: Self::Window) -> bool;
    fn window_rect(&self, window: Self::Window) -> Option<Rect>;
    /// No title bar and no sizing frame.
    fn is_chromeless(&self, window: Self::Window) -> bool;
    fn make_borderless(&self, window: Self::Window, bounds: Bounds) -> Result<(), Self::Error>;
    fn bring_to_front(&self, window: Self::Window);
    fn sleep(&self, duration: Duration);
    /// Time since some fixed start, advanced by `sleep`.
    fn elapsed(&self) -> Duration;
}

/// Paths compared the Windows way: case and slash direction ignored.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let normalize = |path: &Path| path.to_string_lossy().replace('/', "\\").to_lowercase();
    normalize(a) == normalize(b)
}

/// The main window of any running copy of `exe`: an unowned one beats a splash
/// screen or dialog, then the biggest wins.
pub fn running_instance<D: Desktop>(desktop: &D, exe: &Path) -> Option<TopWindow<D::Window>> {
    let mut paths: HashMap<u32, Option<PathBuf>> = HashMap::new();
    desktop
        .top_level_windows()
        .into_iter()
        .filter(|window| {
            paths
                .entry(window.pid)
                .or_insert_with(|| desktop.process_path(window.pid))
                .as_deref()
                .is_some_and(|path| same_path(path, exe))
        })
        .max_by_key(|window| (desktop.is_app_window(window.hwnd), window.area))
}

/// The main window of the started process or of anything in its job.
pub fn find_window<D: Desktop>(
    desktop: &D,
    pid: u32,
    in_job: Option<&dyn Fn(u32) -> bool>,
) -> Option<TopWindow<D::Window>> {
    let mut members = HashMap::new();
    desktop
        .top_level_windows()
        .into_iter()
        .filter(|window| {
            window.pid == pid
                || in_job.is_some_and(|in_job| {
                    *members
                        .entry(window.pid)
                        .or_insert_with(|| in_job(window.pid))
                })
        })
        .max_by_key(|window| (desktop.is_app_window(window.hwnd), window.area))
}

/// What was launched, for telling a launcher's window from the game's.
#[derive(Clone, Copy, Debug, Default)]
pub struct Launch<'a> {
    /// The exe the profile starts.
    pub exe: Option<&'a Path>,
    /// The real game that exe hands off to (an Unreal shipping build).
    pub handoff: Option<&'a Path>,
    /// An app the user picked as the game.
    pub manual: Option<&'a Path>,
}

/// The pid owning the game window among the processes `in_family` accepts: a
/// titled app window, never the launcher's own once it hands off, preferring
/// the app the user picked, then the hand-off target, then the biggest.
pub fn game_window_owner<D: Desktop>(
    desktop: &D,
    in_family: impl Fn(u32) -> bool,
    launch: Launch<'_>,
) -> Option<u32> {
    desktop
        .top_level_windows()
        .into_iter()
        .filter(|window| {
            in_family(window.pid)
                && desktop.is_app_window(window.hwnd)
                && desktop.has_title(window.hwnd)
                && window.area > 0
        })
        .filter(|window| {
            launch.handoff.is_none()
                || !launch.exe.is_some_and(|exe| {
                    desktop
                        .process_path(window.pid)
                        .is_some_and(|path| same_path(&path, exe))
                })
        })
        .max_by_key(|window| {
            let path = desktop.process_path(window.pid);
            let exact = |exe: Option<&Path>| {
                exe.is_some_and(|exe| path.as_deref().is_some_and(|path| same_path(path, exe)))
            };
            (exact(launch.manual), exact(launch.handoff), window.area)
        })
        .map(|window| window.pid)
}

/// How patiently a window is waited for and then held in place.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub poll_interval: Duration,
    pub poll_attempts: u32,
    pub guard_interval: Duration,
    /// Without a software screen area, how long the startup guard lasts.
    pub startup_guard: Duration,
    /// Corrections in a row before the guard gives up on a game that fights it.
    pub guard_fixes: u32,
}

/// Waits for the game's window: the hand-off target's first, then the started
/// process or its job, then any copy of the exe. A window is only returned once
/// the same one is found on two polls in a row, so a splash screen that is
/// replaced is not the one placed. `None` when cancelled or out of attempts.
pub fn settle_window<D: Desktop>(
    desktop: &D,
    pid: u32,
    exe: &Path,
    shipping: Option<&Path>,
    in_job: Option<&dyn Fn(u32) -> bool>,
    cancelled: &dyn Fn() -> bool,
    timing: Timing,
) -> Option<TopWindow<D::Window>> {
    let mut previous = None;
    for _ in 0..timing.poll_attempts {
        desktop.sleep(timing.poll_interval);
        if cancelled() {
            return None;
        }
        let found = shipping
            .and_then(|shipping| running_instance(desktop, shipping))
            .or_else(|| find_window(desktop, pid, in_job))
            .or_else(|| running_instance(desktop, exe));
        let identity = found.map(|window| (window.hwnd, window.pid));
        if let Some(window) = found
            && identity == previous
        {
            return Some(window);
        }
        previous = identity;
    }
    None
}

/// Makes the window borderless on `bounds` and raises it, raising it even when the
/// move is refused (typically an elevated game).
pub fn place<D: Desktop>(desktop: &D, window: D::Window, bounds: Bounds) -> Result<(), D::Error> {
    let placed = desktop.make_borderless(window, bounds);
    desktop.bring_to_front(window);
    placed
}

/// True when a window has no frame and sits on `bounds` (2 px of slack).
pub fn is_placed(chromeless: bool, rect: Rect, bounds: Bounds) -> bool {
    let near = |a: i32, b: i32| (a - b).abs() <= 2;
    chromeless
        && near(rect.left, bounds.x)
        && near(rect.top, bounds.y)
        && near(rect.right - rect.left, bounds.width as i32)
        && near(rect.bottom - rect.top, bounds.height as i32)
}

/// Why the guard stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardEnd {
    Cancelled,
    /// The window closed, or its handle now belongs to another process.
    WindowGone,
    /// The game kept undoing the placement.
    GaveUp,
    /// The startup guard ran its time (no software screen area to keep).
    TimeUp,
}

/// Keeps a placed window on `bounds`: for the whole session with a software screen
/// area, otherwise through the start-up scene changes. A minimized window is
/// left alone. Gives up after `guard_fixes` corrections in a row that did not hold.
pub fn guard<D: Desktop>(
    desktop: &D,
    window: D::Window,
    pid: u32,
    bounds: Bounds,
    keep_in_area: bool,
    cancelled: &dyn Fn() -> bool,
    timing: Timing,
) -> GuardEnd {
    let started = desktop.elapsed();
    let mut fixes = 0;
    while keep_in_area || desktop.elapsed().saturating_sub(started) < timing.startup_guard {
        desktop.sleep(timing.guard_interval);
        if cancelled() {
            return GuardEnd::Cancelled;
        }
        if desktop.window_pid(window) != pid {
            return GuardEnd::WindowGone;
        }
        if desktop.is_minimized(window) {
            continue;
        }
        let Some(rect) = desktop.window_rect(window) else {
            continue;
        };
        if is_placed(desktop.is_chromeless(window), rect, bounds) {
            fixes = 0;
            continue;
        }
        if fixes == timing.guard_fixes {
            return GuardEnd::GaveUp;
        }
        fixes += 1;
        let _ = desktop.make_borderless(window, bounds);
    }
    GuardEnd::TimeUp
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[derive(Clone, Debug)]
    struct FakeWindow {
        hwnd: u32,
        pid: u32,
        rect: Rect,
        app: bool,
        title: bool,
        minimized: bool,
        chromeless: bool,
    }

    fn window(hwnd: u32, pid: u32, width: i32, height: i32) -> FakeWindow {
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

    type Script = Box<dyn Fn(Duration, &mut Vec<FakeWindow>)>;

    /// A desktop whose windows change on a script as fake time passes.
    struct Fake {
        now: Cell<Duration>,
        windows: RefCell<Vec<FakeWindow>>,
        paths: HashMap<u32, &'static str>,
        script: Script,
        refuse_moves: bool,
        moves: Cell<u32>,
        raised: RefCell<Vec<u32>>,
    }

    impl Fake {
        fn new(paths: &[(u32, &'static str)], script: Script) -> Self {
            Self {
                now: Cell::new(Duration::ZERO),
                windows: RefCell::new(Vec::new()),
                paths: paths.iter().copied().collect(),
                script,
                refuse_moves: false,
                moves: Cell::new(0),
                raised: RefCell::new(Vec::new()),
            }
        }

        fn with(&self, hwnd: u32, change: impl FnOnce(&mut FakeWindow)) {
            if let Some(window) = self
                .windows
                .borrow_mut()
                .iter_mut()
                .find(|w| w.hwnd == hwnd)
            {
                change(window);
            }
        }

        fn get(&self, hwnd: u32) -> Option<FakeWindow> {
            self.windows
                .borrow()
                .iter()
                .find(|w| w.hwnd == hwnd)
                .cloned()
        }
    }

    impl Desktop for Fake {
        type Window = u32;
        type Error = &'static str;

        fn top_level_windows(&self) -> Vec<TopWindow<u32>> {
            self.windows
                .borrow()
                .iter()
                .map(|w| TopWindow {
                    hwnd: w.hwnd,
                    pid: w.pid,
                    area: i64::from(w.rect.right - w.rect.left)
                        * i64::from(w.rect.bottom - w.rect.top),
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
            (self.script)(now, &mut self.windows.borrow_mut());
        }
        fn elapsed(&self) -> Duration {
            self.now.get()
        }
    }

    const TIMING: Timing = Timing {
        poll_interval: Duration::from_secs(1),
        poll_attempts: 60,
        guard_interval: Duration::from_millis(500),
        startup_guard: Duration::from_secs(60),
        guard_fixes: 8,
    };

    const AREA: Bounds = Bounds {
        x: 1920,
        y: 0,
        width: 2560,
        height: 1440,
    };

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    const LAUNCHER: &str = "C:/Games/MXGP/MXGP.exe";
    const SHIPPING: &str = "C:/Games/MXGP/MXGP/Binaries/Win64/MXGP-Win64-Shipping.exe";

    #[test]
    fn a_launcher_that_hands_off_gets_the_real_games_window_placed() {
        // The Unreal root launcher (pid 10) starts the shipping build (pid 20,
        // not in any job). At 3 s both show a window, the launcher's bigger;
        // the launcher's closes at 5 s.
        let fake = Fake::new(
            &[(10, LAUNCHER), (20, SHIPPING)],
            Box::new(|now, windows| {
                if now == secs(3) {
                    windows.push(window(1, 10, 2560, 1440));
                    windows.push(window(2, 20, 1280, 720));
                }
                if now == secs(5) {
                    windows.retain(|w| w.pid != 10);
                }
            }),
        );
        let found = settle_window(
            &fake,
            10,
            Path::new(LAUNCHER),
            Some(Path::new(SHIPPING)),
            None,
            &|| false,
            TIMING,
        )
        .unwrap();
        assert_eq!((found.hwnd, found.pid), (2, 20));
        assert_eq!(fake.now.get(), secs(4), "placed on the second sighting");
        place(&fake, found.hwnd, AREA).unwrap();
        let placed = fake.get(2).unwrap();
        assert!(placed.chromeless);
        assert!(is_placed(true, placed.rect, AREA));
        assert_eq!(*fake.raised.borrow(), [2]);
    }

    #[test]
    fn a_child_in_the_launchers_job_is_followed() {
        // A stub (pid 10) starts the game as pid 30 inside its job.
        let fake = Fake::new(
            &[
                (10, "C:/Games/X/start.exe"),
                (30, "C:/Games/X/bin/x64/game.exe"),
            ],
            Box::new(|now, windows| {
                if now == secs(2) {
                    windows.push(window(5, 30, 1920, 1080));
                    windows.push(window(6, 99, 3000, 2000)); // unrelated, bigger
                }
            }),
        );
        let in_job = |pid: u32| pid == 30;
        let found = settle_window(
            &fake,
            10,
            Path::new("C:/Games/X/start.exe"),
            None,
            Some(&in_job),
            &|| false,
            TIMING,
        )
        .unwrap();
        assert_eq!(found.pid, 30);
    }

    #[test]
    fn an_already_running_copy_is_found_by_its_path() {
        let fake = Fake::new(
            &[(40, "c:\\games\\x\\GAME.exe")],
            Box::new(|_, windows| {
                if windows.is_empty() {
                    windows.push(window(7, 40, 800, 600));
                }
            }),
        );
        let found = settle_window(
            &fake,
            12,
            Path::new("C:/Games/X/game.exe"),
            None,
            None,
            &|| false,
            TIMING,
        );
        assert_eq!(found.map(|w| w.pid), Some(40));
    }

    #[test]
    fn a_splash_that_keeps_changing_is_not_placed_until_one_window_stays() {
        let fake = Fake::new(
            &[(10, LAUNCHER)],
            Box::new(|now, windows| {
                windows.clear();
                let s = now.as_secs() as u32;
                // A new splash every second until 5 s, then the game window.
                let hwnd = if s < 5 { 100 + s } else { 500 };
                windows.push(window(hwnd, 10, 1280, 720));
            }),
        );
        let found = settle_window(
            &fake,
            10,
            Path::new(LAUNCHER),
            None,
            None,
            &|| false,
            TIMING,
        )
        .unwrap();
        assert_eq!(found.hwnd, 500);
        assert_eq!(fake.now.get(), secs(6));
    }

    #[test]
    fn an_app_window_beats_a_bigger_owned_dialog() {
        let fake = Fake::new(
            &[(10, LAUNCHER)],
            Box::new(|_, windows| {
                if windows.is_empty() {
                    let mut dialog = window(1, 10, 3000, 2000);
                    dialog.app = false;
                    windows.push(dialog);
                    windows.push(window(2, 10, 1280, 720));
                }
            }),
        );
        let found = find_window(&fake, 10, None);
        assert_eq!(found, None, "nothing before the first poll");
        fake.sleep(secs(1));
        assert_eq!(find_window(&fake, 10, None).map(|w| w.hwnd), Some(2));
    }

    #[test]
    fn waiting_stops_when_cancelled_or_out_of_attempts() {
        let fake = Fake::new(&[], Box::new(|_, _| {}));
        let none = settle_window(&fake, 1, Path::new("a.exe"), None, None, &|| false, TIMING);
        assert_eq!(none, None);
        assert_eq!(fake.now.get(), secs(60));

        let fake = Fake::new(
            &[(1, "a.exe")],
            Box::new(|_, windows| {
                if windows.is_empty() {
                    windows.push(window(1, 1, 800, 600));
                }
            }),
        );
        let polls = Cell::new(0);
        let cancelled = || {
            polls.set(polls.get() + 1);
            polls.get() > 1
        };
        let none = settle_window(&fake, 1, Path::new("a.exe"), None, None, &cancelled, TIMING);
        assert_eq!(none, None, "the second poll would have placed it");
    }

    #[test]
    fn the_owner_is_never_the_launcher_once_it_has_handed_off() {
        let fake = Fake::new(
            &[(10, LAUNCHER), (20, SHIPPING), (30, "C:/Tools/overlay.exe")],
            Box::new(|_, windows| {
                if windows.is_empty() {
                    windows.push(window(1, 10, 3000, 2000)); // launcher, biggest
                    windows.push(window(2, 20, 1280, 720));
                    let mut untitled = window(3, 30, 2000, 2000);
                    untitled.title = false;
                    windows.push(untitled);
                }
            }),
        );
        fake.sleep(secs(1));
        let family = |pid: u32| [10, 20, 30].contains(&pid);
        let handed_off = Launch {
            exe: Some(Path::new(LAUNCHER)),
            handoff: Some(Path::new(SHIPPING)),
            manual: None,
        };
        assert_eq!(game_window_owner(&fake, family, handed_off), Some(20));
        // Without a hand-off target the biggest titled app window wins.
        let plain = Launch {
            exe: Some(Path::new(LAUNCHER)),
            ..Launch::default()
        };
        assert_eq!(game_window_owner(&fake, family, plain), Some(10));
        // The app the user picked wins over size.
        let picked = Launch {
            manual: Some(Path::new(SHIPPING)),
            ..plain
        };
        assert_eq!(game_window_owner(&fake, family, picked), Some(20));
        assert_eq!(game_window_owner(&fake, |pid| pid == 99, plain), None);
    }

    fn placed_game(script: Script) -> Fake {
        let fake = Fake::new(&[(20, SHIPPING)], script);
        fake.windows.borrow_mut().push(window(2, 20, 1280, 720));
        place(&fake, 2, AREA).unwrap();
        fake
    }

    #[test]
    fn the_guard_puts_back_a_frame_the_game_restores_on_a_scene_change() {
        let fake = placed_game(Box::new(|now, windows| {
            if now == secs(10) {
                windows[0].chromeless = false;
                windows[0].rect = Rect {
                    left: 0,
                    top: 0,
                    right: 1280,
                    bottom: 720,
                };
            }
        }));
        let end = guard(&fake, 2, 20, AREA, false, &|| false, TIMING);
        assert_eq!(end, GuardEnd::TimeUp);
        assert_eq!(fake.moves.get(), 2, "the placement plus one correction");
        let game = fake.get(2).unwrap();
        assert!(is_placed(game.chromeless, game.rect, AREA));
        assert!(fake.now.get() >= secs(60));
    }

    #[test]
    fn the_guard_gives_up_on_a_game_that_fights_it() {
        let fake = placed_game(Box::new(|_, windows| {
            windows[0].chromeless = false; // undone after every correction
        }));
        let end = guard(&fake, 2, 20, AREA, true, &|| false, TIMING);
        assert_eq!(end, GuardEnd::GaveUp);
        assert_eq!(fake.moves.get(), 1 + TIMING.guard_fixes);
    }

    #[test]
    fn the_guard_leaves_a_minimized_game_alone_and_stops_when_it_closes() {
        let fake = placed_game(Box::new(|now, windows| {
            if now == secs(5) {
                windows[0].minimized = true;
                windows[0].chromeless = false;
            }
            if now == secs(30) {
                windows.clear();
            }
        }));
        let end = guard(&fake, 2, 20, AREA, true, &|| false, TIMING);
        assert_eq!(end, GuardEnd::WindowGone);
        assert_eq!(fake.moves.get(), 1, "no correction while minimized");
    }

    #[test]
    fn the_guard_stops_when_a_reused_handle_belongs_to_another_process() {
        let fake = placed_game(Box::new(|now, windows| {
            if now == secs(3) {
                windows[0].pid = 77;
            }
        }));
        assert_eq!(
            guard(&fake, 2, 20, AREA, true, &|| false, TIMING),
            GuardEnd::WindowGone
        );
        let fake = placed_game(Box::new(|_, _| {}));
        assert_eq!(
            guard(&fake, 2, 20, AREA, true, &|| true, TIMING),
            GuardEnd::Cancelled
        );
    }

    #[test]
    fn a_refused_move_is_reported_but_the_window_is_still_raised() {
        let mut fake = Fake::new(&[(20, SHIPPING)], Box::new(|_, _| {}));
        fake.refuse_moves = true;
        fake.windows.borrow_mut().push(window(2, 20, 1280, 720));
        assert_eq!(place(&fake, 2, AREA), Err("access denied"));
        assert_eq!(*fake.raised.borrow(), [2]);
    }

    #[test]
    fn placed_means_frameless_and_on_the_area_within_two_pixels() {
        let on_area = Rect {
            left: 1921,
            top: 0,
            right: 4480,
            bottom: 1440,
        };
        assert!(is_placed(true, on_area, AREA));
        assert!(!is_placed(false, on_area, AREA));
        assert!(!is_placed(true, Rect { left: 0, ..on_area }, AREA));
        assert!(!is_placed(
            true,
            Rect {
                right: 4470,
                ..on_area
            },
            AREA
        ));
    }

    #[test]
    fn paths_match_ignoring_case_and_slashes() {
        assert!(same_path(
            Path::new("C:/Games/A.exe"),
            Path::new(r"c:\games\a.EXE")
        ));
        assert!(!same_path(
            Path::new("C:/Games/A.exe"),
            Path::new("C:/Games/B.exe")
        ));
    }
}

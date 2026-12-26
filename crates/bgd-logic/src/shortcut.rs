//! Following a launcher shortcut to the game it starts. The game is rarely a
//! child of the shortcut (Steam, a launcher, a `start` stub), so the programs that
//! open game-sized windows afterwards are watched and the busiest is taken.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    BusyWindow, choose_busy,
    desktop::{Desktop, same_path},
    is_inside_dir,
};

/// What running a launcher shortcut came to.
#[derive(Debug, PartialEq, Eq)]
pub enum ShortcutEvent {
    /// The game that is running, or that appeared after the shortcut ran.
    Game(PathBuf),
    Failed(String),
}

/// The process, file and shell calls a shortcut run makes besides the window ones.
pub trait ShortcutHost: Desktop {
    fn own_pid(&self) -> u32;
    /// Creation time (FILETIME) of a running process.
    fn process_created(&self, pid: u32) -> Option<u64>;
    /// Every running copy of `exe`, window or not.
    fn copies(&self, exe: &Path) -> Vec<u32>;
    /// Processor time used, kernel and user, in 100 ns units.
    fn cpu_ticks(&self, pid: u32) -> Option<u64>;
    /// Graphics-card use by pid since the previous call, percent.
    fn gpu_load(&self) -> HashMap<u32, f64>;
    /// The current time as a FILETIME.
    fn system_time(&self) -> u64;
    fn is_file(&self, path: &Path) -> bool;
    fn exists(&self, path: &Path) -> bool {
        self.is_file(path)
    }
    /// Where a shortcut points, or `None` when that is not a file (a Store app).
    fn shortcut_target(&self, lnk: &Path) -> Result<Option<PathBuf>, String>;
    /// Opens the shortcut the way a double click does.
    fn shell_open(&self, lnk: &Path) -> Result<(), String>;
    fn system_root(&self) -> String;
}

/// Programs a shortcut passes through on the way to the game: launchers and
/// terminals outside the Windows folder (cmd, scripts and the shell live inside it).
pub const LAUNCHER_PROCESSES: [&str; 16] = [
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
pub const MIN_GAME_AREA: i64 = 640 * 360;
/// Account switches and first-run updates make a launcher slow; this is the ceiling.
pub const SHORTCUT_TIMEOUT: Duration = Duration::from_secs(300);

/// A launcher, terminal or anything in the Windows folder: never the game.
pub fn is_launcher(exe: &Path, system_root: &str) -> bool {
    let path = exe.to_string_lossy();
    // Split on either slash so the rule reads Windows paths on any host.
    let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
    is_inside_dir(&path, system_root) || LAUNCHER_PROCESSES.contains(&name.to_lowercase().as_str())
}

/// Each program that opened a window after `launched` (a FILETIME) with the area of
/// its biggest one. Launchers, shells and windows too small for a game are skipped.
pub fn new_windows<H: ShortcutHost>(host: &H, launched: u64) -> Vec<(PathBuf, i64)> {
    let own = host.own_pid();
    let root = host.system_root();
    let mut programs: Vec<(PathBuf, i64)> = Vec::new();
    let windows = host.top_level_windows().into_iter().filter(|window| {
        window.pid != own && window.area >= MIN_GAME_AREA && host.is_app_window(window.hwnd)
    });
    for window in windows {
        let Some(created) = host.process_created(window.pid) else {
            continue;
        };
        let Some(exe) = host
            .process_path(window.pid)
            .filter(|exe| !is_launcher(exe, &root))
        else {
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
pub struct Candidate {
    pub exe: PathBuf,
    pub area: i64,
    /// One-second readings of its activity so far.
    pub polls: u32,
    /// Those readings added up: processor use (one core is 100) plus graphics-card use.
    pub busy: f64,
}

/// The game among the programs that have a window now: the one we already expect,
/// else the one that clearly works hardest. `None` means keep watching.
pub fn choose(candidates: &[Candidate], expected: &[PathBuf]) -> Option<usize> {
    let busy = candidates
        .iter()
        .map(|candidate| BusyWindow {
            polls: candidate.polls,
            busy: candidate.busy,
            area: candidate.area,
            expected: expected.iter().any(|exe| same_path(exe, &candidate.exe)),
        })
        .collect::<Vec<_>>();
    choose_busy(&busy)
}

/// Rates the programs that open windows after a shortcut ran.
pub struct Watcher {
    launched: u64,
    seen: Vec<Candidate>,
    /// Processor time of each pid at the previous poll (100 ns units).
    cpu: HashMap<u32, u64>,
    at: Duration,
}

impl Watcher {
    pub fn new<H: ShortcutHost>(host: &H, launched: u64) -> Self {
        Self {
            launched,
            seen: Vec::new(),
            cpu: HashMap::new(),
            at: host.elapsed(),
        }
    }

    /// Reads every new window and its program's activity since the last poll; the
    /// game once it stands out.
    pub fn poll<H: ShortcutHost>(&mut self, host: &H, expected: &[PathBuf]) -> Option<PathBuf> {
        let gpu = host.gpu_load();
        let now = host.elapsed();
        let seconds = now.saturating_sub(self.at).as_secs_f64().max(0.001);
        self.at = now;
        let mut cpu = HashMap::new();
        let mut current = Vec::new();
        for (exe, area) in new_windows(host, self.launched) {
            // Helper processes count: a game spreads its work over several.
            let (mut busy, mut measured) = (0.0, false);
            for pid in host.copies(&exe) {
                let Some(ticks) = host.cpu_ticks(pid) else {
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

/// Runs the shortcut and watches for its game. `remembered` is the game a previous
/// run found. `None` when cancelled.
pub fn run_shortcut<H: ShortcutHost>(
    host: &H,
    lnk: &Path,
    remembered: Option<PathBuf>,
    cancelled: &dyn Fn() -> bool,
    poll_interval: Duration,
) -> Option<ShortcutEvent> {
    let failed = |message: String| Some(ShortcutEvent::Failed(message));
    if !host.is_file(lnk) {
        return failed(format!("The shortcut {} was not found.", lnk.display()));
    }
    let target = match host.shortcut_target(lnk) {
        Ok(target) => target,
        Err(error) => return failed(error),
    };
    if let Some(missing) = target.as_ref().filter(|target| !host.exists(target)) {
        return failed(format!(
            "The shortcut {} points to {}, which does not exist.",
            lnk.display(),
            missing.display()
        ));
    }
    // The game this shortcut led to last time, or the shortcut's own target when
    // that is the game itself.
    let root = host.system_root();
    let expected = remembered
        .into_iter()
        .chain(target.filter(|target| !is_launcher(target, &root)))
        .collect::<Vec<_>>();
    // Never start a second copy of a game that is already up.
    if let Some(running) = expected.iter().find(|exe| !host.copies(exe).is_empty()) {
        return Some(ShortcutEvent::Game(running.clone()));
    }

    let launched = host.system_time();
    if let Err(error) = host.shell_open(lnk) {
        return failed(error);
    }
    // The game is the new program that works hardest (processor plus graphics
    // card) among those with a window, so an add-on that sits idle loses; a lone
    // add-on that stays busy for about 20 seconds before the game's window opens
    // would win, and "Forget" in the profile clears a wrong memory.
    let mut watcher = Watcher::new(host, launched);
    let deadline = host.elapsed() + SHORTCUT_TIMEOUT;
    while host.elapsed() < deadline {
        host.sleep(poll_interval);
        if cancelled() {
            return None;
        }
        if let Some(game) = watcher.poll(host, &expected) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{Fake, filetime, window};

    const LNK: &str = "C:/Users/me/Desktop/MX Bikes.lnk";
    const CMD: &str = r"C:\Windows\System32\cmd.exe";
    const STEAM: &str = "D:/Steam/steam.exe";
    const ADDON: &str = "D:/mx/addon.exe";
    const GAME: &str = "D:/mx/mxbikes.exe";
    const SECOND: Duration = Duration::from_secs(1);

    fn run(fake: &Fake, remembered: Option<&str>) -> Option<ShortcutEvent> {
        run_shortcut(
            fake,
            Path::new(LNK),
            remembered.map(PathBuf::from),
            &|| false,
            SECOND,
        )
    }

    fn game(path: &str) -> Option<ShortcutEvent> {
        Some(ShortcutEvent::Game(PathBuf::from(path)))
    }

    /// Like MX Bikes.lnk: cmd starts Steam, then an add-on (bigger, idle) at 3 s
    /// and the game (busy: half a core plus the graphics card) at 5 s.
    fn mx_bikes() -> Fake {
        let mut fake = Fake::new(
            &[(10, CMD), (11, STEAM), (20, ADDON), (30, GAME)],
            Box::new(|now, world| {
                let s = now.as_secs();
                if s == 1 {
                    world.windows.push(window(110, 11, 1280, 800)); // Steam's window
                    world.cpu.insert(11, 0);
                }
                if s == 3 {
                    world.windows.push(window(120, 20, 1600, 900));
                    world.cpu.insert(20, 0);
                }
                if s == 5 {
                    world.windows.push(window(130, 30, 1280, 720));
                    world.cpu.insert(30, 0);
                }
                // Steam and the add-on barely work; the game is busy.
                for (pid, per_second) in [(11, 100_000), (20, 50_000), (30, 5_000_000)] {
                    if let Some(ticks) = world.cpu.get_mut(&pid) {
                        *ticks += per_second;
                    }
                }
                if world.cpu.contains_key(&30) {
                    world.gpu.insert(30, 60.0);
                }
            }),
        );
        fake.files = vec![LNK, CMD];
        fake.target = Ok(Some(CMD));
        for (pid, at) in [(10, 0), (11, 1), (20, 3), (30, 5)] {
            fake.created.insert(pid, filetime(at));
        }
        fake
    }

    #[test]
    fn a_shortcut_leads_to_the_busy_game_not_the_idle_addon_or_the_launcher() {
        let fake = mx_bikes();
        assert_eq!(run(&fake, None), game(GAME));
        assert_eq!(fake.opened.get(), 1);
        // Every window needs five measured seconds first: the game's opens at
        // 5 s and is measured from 6 s on.
        assert!(
            fake.now.get() >= Duration::from_secs(10),
            "{:?}",
            fake.now.get()
        );
    }

    #[test]
    fn the_remembered_game_is_taken_at_its_first_measurement() {
        let fake = mx_bikes();
        assert_eq!(run(&fake, Some("d:\\MX\\MXBIKES.EXE")), game(GAME));
        // Its window opens at 5 s and is first measured a second later.
        assert_eq!(fake.now.get(), Duration::from_secs(6));
    }

    #[test]
    fn a_game_already_running_is_reported_without_running_the_shortcut() {
        let fake = mx_bikes();
        fake.world.borrow_mut().cpu.insert(30, 0);
        assert_eq!(run(&fake, Some(GAME)), game(GAME));
        assert_eq!(fake.opened.get(), 0);
    }

    #[test]
    fn a_shortcut_straight_to_the_game_expects_its_target() {
        let mut fake = mx_bikes();
        fake.target = Ok(Some(GAME));
        fake.files.push(GAME);
        assert_eq!(run(&fake, None), game(GAME));
        assert_eq!(fake.now.get(), Duration::from_secs(6));
    }

    #[test]
    fn windows_from_before_the_launch_small_ones_and_dialogs_do_not_count() {
        let mut fake = Fake::new(
            &[
                (11, STEAM),
                (20, ADDON),
                (30, GAME),
                (40, "D:/old/game.exe"),
                (50, "D:/x/login.exe"),
            ],
            Box::new(|_, _| {}),
        );
        for (pid, at) in [(11, 6), (20, 6), (30, 6), (40, 1), (50, 6)] {
            fake.created.insert(pid, filetime(at));
        }
        {
            let windows = &mut fake.world.borrow_mut().windows;
            windows.push(window(140, 40, 1920, 1080)); // opened before the launch
            windows.push(window(111, 11, 1920, 1080)); // a launcher
            let mut dialog = window(120, 20, 1920, 1080);
            dialog.app = false;
            windows.push(dialog);
            windows.push(window(150, 50, 400, 300)); // too small for a game
            windows.push(window(131, 30, 800, 600));
            windows.push(window(132, 30, 1280, 720)); // the same program's bigger one
        }
        assert_eq!(
            new_windows(&fake, filetime(5)),
            [(PathBuf::from(GAME), 1280 * 720)]
        );
    }

    #[test]
    fn a_launcher_folder_or_terminal_is_never_the_game() {
        let root = r"C:\Windows";
        assert!(is_launcher(Path::new(CMD), root));
        assert!(is_launcher(Path::new(r"D:\Steam\steamwebhelper.exe"), root));
        assert!(is_launcher(Path::new(r"D:\Steam\Steam.EXE"), root));
        assert!(!is_launcher(Path::new(r"D:\Steam\mxbikes.exe"), root));
        assert!(!is_launcher(Path::new(r"C:\WindowsGames\game.exe"), root));
    }

    #[test]
    fn missing_shortcuts_and_targets_are_reported() {
        let mut fake = mx_bikes();
        fake.files.clear();
        assert!(
            matches!(run(&fake, None), Some(ShortcutEvent::Failed(m)) if m.contains("was not found"))
        );
        let mut fake = mx_bikes();
        fake.target = Ok(Some("D:/gone/game.exe"));
        assert!(
            matches!(run(&fake, None), Some(ShortcutEvent::Failed(m)) if m.contains("which does not exist"))
        );
        let mut fake = mx_bikes();
        fake.target = Err("Shortcut: bad file".to_owned());
        assert_eq!(
            run(&fake, None),
            Some(ShortcutEvent::Failed("Shortcut: bad file".to_owned()))
        );
        let mut fake = mx_bikes();
        fake.open_error = Some("Could not run it".to_owned());
        assert_eq!(
            run(&fake, None),
            Some(ShortcutEvent::Failed("Could not run it".to_owned()))
        );
    }

    #[test]
    fn a_store_app_shortcut_without_a_file_target_is_still_run() {
        let mut fake = mx_bikes();
        fake.target = Ok(None);
        assert_eq!(run(&fake, None), game(GAME));
    }

    #[test]
    fn no_game_window_times_out_after_five_minutes() {
        let mut fake = Fake::new(&[], Box::new(|_, _| {}));
        fake.files = vec![LNK];
        let event = run(&fake, None);
        assert!(
            matches!(&event, Some(ShortcutEvent::Failed(m)) if m.contains("within 5 minutes")),
            "{event:?}"
        );
        assert_eq!(fake.now.get(), SHORTCUT_TIMEOUT);
    }

    #[test]
    fn a_cancelled_run_reports_nothing() {
        let fake = mx_bikes();
        let polls = std::cell::Cell::new(0);
        let cancelled = || {
            polls.set(polls.get() + 1);
            polls.get() > 3
        };
        assert_eq!(
            run_shortcut(&fake, Path::new(LNK), None, &cancelled, SECOND),
            None
        );
        assert_eq!(fake.now.get(), Duration::from_secs(4));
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
}

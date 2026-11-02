use std::{path::Path, process::Command, thread, time::Duration};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        UI::WindowsAndMessaging::{
            EnumWindows, GWL_STYLE, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
            HWND_TOP, IsWindowVisible, SWP_FRAMECHANGED, SWP_SHOWWINDOW, SetWindowLongPtrW,
            SetWindowPos, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
            WS_THICKFRAME,
        },
    },
    core::BOOL,
};

use crate::display::Bounds;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const POLL_ATTEMPTS: u32 = 60;

/// Starts `exe` and, when `bounds` is given, makes its window borderless on that area.
pub fn launch(exe: &Path, bounds: Option<Bounds>) -> Result<(), String> {
    let mut command = Command::new(exe);
    if let Some(dir) = exe.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        command.current_dir(dir);
    }
    let child = command
        .spawn()
        .map_err(|error| format!("Could not start {}: {error}", exe.display()))?;
    if let Some(bounds) = bounds {
        let pid = child.id();
        thread::spawn(move || place_window(pid, bounds));
    }
    Ok(())
}

// ponytail: matches by the launched PID only, so launcher stubs that hand off to another
// process are not followed, placement happens once, and elevated games cannot be moved
// (UIPI). Add a process-tree or exe-name match if a game needs it.
fn place_window(pid: u32, bounds: Bounds) {
    let mut previous = None;
    for _ in 0..POLL_ATTEMPTS {
        thread::sleep(POLL_INTERVAL);
        let found = find_window(pid);
        // The same window on two polls in a row means it is past its splash screen.
        if found.is_some() && found == previous {
            if let Some(hwnd) = found {
                make_borderless(hwnd, bounds);
            }
            return;
        }
        previous = found;
    }
}

struct Search {
    pid: u32,
    best: Option<(HWND, i64)>,
}

unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let search = unsafe { &mut *(lparam.0 as *mut Search) };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let mut rect = RECT::default();
    if pid == search.pid
        && unsafe { IsWindowVisible(hwnd) }.as_bool()
        && unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok()
    {
        let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
        if search.best.is_none_or(|(_, best)| area > best) {
            search.best = Some((hwnd, area));
        }
    }
    true.into()
}

fn find_window(pid: u32) -> Option<HWND> {
    let mut search = Search { pid, best: None };
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize)) };
    search.best.map(|(hwnd, _)| hwnd)
}

fn make_borderless(hwnd: HWND, bounds: Bounds) {
    let chrome = (WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0;
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        SetWindowLongPtrW(hwnd, GWL_STYLE, ((style & !chrome) | WS_POPUP.0) as isize);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            bounds.x,
            bounds.y,
            bounds.width as i32,
            bounds.height as i32,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launching_a_missing_exe_reports_an_error() {
        let error = launch(Path::new(r"C:\definitely\missing\game.exe"), None).unwrap_err();
        assert!(error.contains("Could not start"), "{error}");
    }
}

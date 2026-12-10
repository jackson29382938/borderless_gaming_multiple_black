//! Remembers where every window sat, and whether it was minimized, so a mode
//! can hand the desktop back exactly as it found it.
//!
//! ponytail: in memory only, so a restart while a mode is on forgets it, and
//! windows opened meanwhile stay where they are. Persist it if that matters.

use std::{mem::size_of, path::Path};

use windows::Win32::{
    Foundation::{HWND, RECT},
    System::Threading::GetCurrentProcessId,
    UI::WindowsAndMessaging::{
        GetClassNameW, GetWindowPlacement, GetWindowRect, HWND_TOP, IsIconic, IsWindow,
        SW_FORCEMINIMIZE, SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPlacement, SetWindowPos, ShowWindow,
        WINDOWPLACEMENT,
    },
};

use crate::{display::Bounds, game};

const MINIMIZED: u32 = SW_SHOWMINIMIZED.0 as u32;
const NORMAL: u32 = SW_SHOWNORMAL.0 as u32;

struct Saved {
    hwnd: HWND,
    pid: u32,
    placement: WINDOWPLACEMENT,
}

/// The app windows that were open, topmost first.
pub(crate) struct Layout(Vec<Saved>);

/// Remembers the open windows; with `only`, just those centred on that monitor.
pub(crate) fn capture(only: Option<Bounds>) -> Layout {
    let own = unsafe { GetCurrentProcessId() };
    let saved = game::top_level_windows()
        .into_iter()
        .filter(|window| {
            window.pid != own
                && game::is_app_window(window.hwnd)
                && !game::window_title(window.hwnd).is_empty()
                && !is_desktop(window.hwnd)
        })
        .filter_map(|window| {
            let (placement, rect) = placement_of(window.hwnd)?;
            only.is_none_or(|bounds| is_on(bounds, rect))
                .then_some(Saved {
                    hwnd: window.hwnd,
                    pid: window.pid,
                    placement,
                })
        })
        .collect();
    Layout(saved)
}

/// Whether the window sits mostly on the monitor, minimized ones by where they reappear.
pub(crate) fn is_on_monitor(hwnd: HWND, bounds: Bounds) -> bool {
    placement_of(hwnd).is_some_and(|(_, rect)| is_on(bounds, rect))
}

/// The window's placement and the rectangle it currently occupies on screen.
fn placement_of(hwnd: HWND) -> Option<(WINDOWPLACEMENT, RECT)> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok()?;
    // A minimized window sits off-screen; where it would reappear counts.
    let mut rect = placement.rcNormalPosition;
    if placement.showCmd != MINIMIZED {
        unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    }
    Some((placement, rect))
}

impl Layout {
    /// Minimizes the windows that are showing; those already minimized stay so.
    /// The windows of `keep`, the game itself, leave the layout untouched.
    pub(crate) fn minimize(&mut self, keep: Option<&Path>) {
        self.0.retain(|saved| {
            !keep.is_some_and(|keep| {
                game::process_path(saved.pid).is_some_and(|path| game::same_path(keep, &path))
            })
        });
        for saved in &self.0 {
            if !unsafe { IsIconic(saved.hwnd) }.as_bool() {
                // Forced, so one hung app cannot stall the rest.
                let _ = unsafe { ShowWindow(saved.hwnd, SW_FORCEMINIMIZE) };
            }
        }
    }

    /// Puts every remembered window back where and how it was, stacked as before.
    pub(crate) fn restore(self) {
        // Bottom to top, each raised over the ones restored before it.
        for saved in self.0.into_iter().rev() {
            if !unsafe { IsWindow(Some(saved.hwnd)) }.as_bool() {
                continue;
            }
            let mut placement = saved.placement;
            placement.showCmd = quiet(placement.showCmd);
            let _ = unsafe { SetWindowPlacement(saved.hwnd, &placement) };
            let _ = unsafe {
                SetWindowPos(
                    saved.hwnd,
                    Some(HWND_TOP),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            };
        }
    }
}

/// The wallpaper window is visible and titled, but is not an app.
fn is_desktop(hwnd: HWND) -> bool {
    let mut class = [0_u16; 16];
    let len = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..len]) == "Progman"
}

fn is_on(bounds: Bounds, rect: RECT) -> bool {
    let (x, y) = (
        bgd_logic::midpoint(rect.left, rect.right),
        bgd_logic::midpoint(rect.top, rect.bottom),
    );
    (bounds.x..bounds.x + bounds.width as i32).contains(&x)
        && (bounds.y..bounds.y + bounds.height as i32).contains(&y)
}

/// Shows a window as it was without stealing the focus.
fn quiet(show_cmd: u32) -> u32 {
    match show_cmd {
        MINIMIZED => SW_SHOWMINNOACTIVE.0 as u32,
        NORMAL => SW_SHOWNOACTIVATE.0 as u32,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_belong_to_the_monitor_under_their_centre_and_come_back_quietly() {
        let left = Bounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let right = Bounds { x: 1920, ..left };
        let on_right = RECT {
            left: 2000,
            top: 100,
            right: 3000,
            bottom: 900,
        };
        // Half over the seam, but centred on the left monitor.
        let straddling = RECT {
            left: 1500,
            top: 100,
            right: 2100,
            bottom: 900,
        };
        assert!(is_on(right, on_right) && !is_on(left, on_right));
        assert!(is_on(left, straddling) && !is_on(right, straddling));

        assert_eq!(quiet(MINIMIZED), SW_SHOWMINNOACTIVE.0 as u32);
        assert_eq!(quiet(NORMAL), SW_SHOWNOACTIVATE.0 as u32);
    }
}

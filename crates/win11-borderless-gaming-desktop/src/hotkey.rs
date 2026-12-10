//! A global hotkey that leaves Gaming Mode while a game has the whole screen.
//! The combination is the user's choice (`bgd_logic::hotkey`); Ctrl+Alt+G by default.

use std::{sync::mpsc, thread};

use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
        },
        WindowsAndMessaging::{
            GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
            WM_USER,
        },
    },
};

pub use bgd_logic::hotkey::Hotkey;

const ID: i32 = 1;

/// Holds the hotkey until dropped.
pub struct ExitHotkey {
    thread_id: u32,
}

impl ExitHotkey {
    /// Registers the hotkey and calls `on_press` from its thread for each press.
    /// `None` when another app already owns the combination.
    pub fn register(hotkey: Hotkey, on_press: impl Fn() + Send + 'static) -> Option<Self> {
        let (ready, registered) = mpsc::channel();
        thread::spawn(move || {
            // Creates this thread's message queue so a quit posted early is not lost.
            let mut message = MSG::default();
            let _ = unsafe { PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE) };
            let registered = unsafe {
                RegisterHotKey(
                    None,
                    ID,
                    HOT_KEY_MODIFIERS(hotkey.modifiers()) | MOD_NOREPEAT,
                    hotkey.virtual_key(),
                )
            }
            .is_ok();
            let _ = ready.send(registered.then(|| unsafe { GetCurrentThreadId() }));
            if !registered {
                return;
            }
            // 0 is WM_QUIT and -1 an error; both end the loop.
            while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                if message.message == WM_HOTKEY {
                    on_press();
                }
            }
            let _ = unsafe { UnregisterHotKey(None, ID) };
        });
        registered
            .recv()
            .ok()
            .flatten()
            .map(|thread_id| Self { thread_id })
    }
}

impl Drop for ExitHotkey {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_combination_can_only_be_held_once() {
        // Another running copy may already own it; only check what this process holds.
        let hotkey = bgd_logic::hotkey::default_restore_hotkey();
        if let Some(_held) = ExitHotkey::register(hotkey, || {}) {
            assert!(ExitHotkey::register(hotkey, || {}).is_none());
        }
    }
}

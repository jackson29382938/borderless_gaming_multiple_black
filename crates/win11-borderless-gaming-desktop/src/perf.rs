//! Performance: gives the game the processor, the graphics scheduler and the
//! fastest power plan while Gaming Mode is on. The power plan is written to a recovery file first, so a
//! crash cannot leave the computer on High Performance; the next start puts the
//! original back.

use std::{
    collections::HashSet,
    ffi::c_void,
    fs,
    mem::size_of,
    path::{Path, PathBuf},
    ptr,
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree},
        System::{
            Power::{PowerGetActiveScheme, PowerSetActiveScheme},
            Threading::{
                HIGH_PRIORITY_CLASS, OpenProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, ProcessPowerThrottling,
                SetPriorityClass, SetProcessInformation,
            },
        },
    },
    core::GUID,
};

use crate::{game, gui};

const POWER_FILE: &str = "power_plan.txt";

/// Windows' own plans, in the order they are tried. Ultimate Performance only
/// exists where the user has added it.
const ULTIMATE: GUID = GUID::from_u128(0xe9a42b02_d5df_448d_aa00_03f14749eb61);
const HIGH: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);

/// How often the game's processes are looked at again: a game that starts helper
/// processes later (they do not inherit the priority) catches up within this.
const BOOST_INTERVAL: Duration = Duration::from_secs(3);

/// Counts boosts, so the thread of an earlier one stops once Gaming Mode ends.
static BOOST: AtomicU32 = AtomicU32::new(0);

/// The graphics scheduler's High class (`D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH`).
const GPU_PRIORITY_HIGH: i32 = 4;

// Not wrapped by the `windows` crate.
#[link(name = "gdi32", kind = "raw-dylib")]
unsafe extern "system" {
    fn D3DKMTSetProcessSchedulingPriorityClass(process: HANDLE, class: i32) -> i32;
}

/// Gives every process of `exe` high CPU priority and keeps Windows from
/// throttling it, now and as new ones appear, until `release`.
///
/// ponytail: the priority is left as is when Gaming Mode ends, which is harmless
/// for a game that keeps running. Real-time priority is avoided on purpose: it can
/// starve the mouse, keyboard and audio. Add a restore if High ever matters.
pub(crate) fn boost_game(exe: &Path) {
    let generation = BOOST.fetch_add(1, Ordering::SeqCst) + 1;
    let exe: PathBuf = exe.to_path_buf();
    thread::spawn(move || {
        let mut done: HashSet<u32> = HashSet::new();
        while BOOST.load(Ordering::SeqCst) == generation {
            let running: Vec<u32> = game::copies(&exe).into_iter().map(|(pid, _)| pid).collect();
            done.retain(|pid| running.contains(pid));
            for pid in running {
                if done.insert(pid) {
                    boost_process(pid);
                }
            }
            thread::sleep(BOOST_INTERVAL);
        }
    });
}

/// Switches to the High Performance plan, remembering the one it replaces.
pub(crate) fn power_high() -> Result<(), String> {
    let original = active_scheme().ok_or("Performance: the power plan could not be read.")?;
    if original == HIGH || original == ULTIMATE {
        return Ok(());
    }
    let path =
        gui::recovery_file(POWER_FILE).ok_or("Performance: the recovery folder is unavailable.")?;
    fs::write(&path, encode(original))
        .map_err(|error| format!("Performance: could not save the power plan: {error}"))?;
    if [ULTIMATE, HIGH]
        .iter()
        .any(|scheme| unsafe { PowerSetActiveScheme(None, Some(ptr::from_ref(scheme))) } == ERROR_SUCCESS)
    {
        Ok(())
    } else {
        let _ = fs::remove_file(path);
        Err("Performance: Windows would not switch to the High Performance power plan.".to_owned())
    }
}

/// Stops boosting and puts the original power plan back. Idempotent; also runs at
/// start-up to repair a crash.
pub(crate) fn release() {
    BOOST.fetch_add(1, Ordering::SeqCst);
    let Some(path) = gui::recovery_file(POWER_FILE) else {
        return;
    };
    if let Ok(text) = fs::read_to_string(&path)
        && let Some(original) = decode(&text)
        // A plan the user picked since is theirs to keep.
        && active_scheme().is_some_and(|now| now == HIGH || now == ULTIMATE)
    {
        let _ = unsafe { PowerSetActiveScheme(None, Some(ptr::from_ref(&original))) };
    }
    let _ = fs::remove_file(path);
}

/// High priority, and an opt-out from the efficiency throttling and timer
/// resolution limits Windows applies to processes it considers unimportant.
/// Returns whether the priority was raised; a protected or elevated game stays as it is.
fn boost_process(pid: u32) -> bool {
    let Ok(process) = (unsafe {
        OpenProcess(
            PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }) else {
        return false;
    };
    let raised = unsafe { SetPriorityClass(process, HIGH_PRIORITY_CLASS) }.is_ok();
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    // Not on every Windows build; the priority above is what matters.
    let _ = unsafe {
        SetProcessInformation(
            process,
            ProcessPowerThrottling,
            ptr::from_ref(&state).cast::<c_void>(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    // The graphics scheduler serves the game's GPU work before other programs'.
    // ponytail: High disk priority is refused without administrator rights, so
    // it is not tried.
    let _ = unsafe { D3DKMTSetProcessSchedulingPriorityClass(process, GPU_PRIORITY_HIGH) };
    let _ = unsafe { CloseHandle(process) };
    raised
}

fn active_scheme() -> Option<GUID> {
    let mut scheme: *mut GUID = ptr::null_mut();
    if unsafe { PowerGetActiveScheme(None, &mut scheme) } != ERROR_SUCCESS || scheme.is_null() {
        return None;
    }
    let guid = unsafe { *scheme };
    let _ = unsafe { LocalFree(Some(HLOCAL(scheme.cast()))) };
    Some(guid)
}

fn encode(scheme: GUID) -> String {
    format!("{:032x}", scheme.to_u128())
}

fn decode(text: &str) -> Option<GUID> {
    u128::from_str_radix(text.trim(), 16)
        .ok()
        .map(GUID::from_u128)
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetPriorityClass,
    };

    use super::*;

    #[test]
    fn power_plans_round_trip_and_a_process_can_be_raised() {
        assert_eq!(decode(&encode(HIGH)), Some(HIGH));
        assert_eq!(decode(&encode(ULTIMATE)), Some(ULTIMATE));
        assert_eq!(decode("not a guid"), None);
        assert!(active_scheme().is_some());

        // Safe to try on the test process itself.
        assert!(boost_process(unsafe { GetCurrentProcessId() }));
        assert_eq!(
            unsafe { GetPriorityClass(GetCurrentProcess()) },
            HIGH_PRIORITY_CLASS.0
        );
    }
}

//! Temporary game CPU priority and optional AC-only power tuning.

use std::{fs, path::Path, ptr};

use windows::{
    Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, ERROR_SUCCESS, HLOCAL, LocalFree},
        System::{
            Power::{
                GetSystemPowerStatus, PowerGetActiveScheme, PowerSetActiveScheme,
                SYSTEM_POWER_STATUS,
            },
            Threading::{
                ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass,
                IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_CREATION_FLAGS,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, SetPriorityClass,
            },
        },
    },
    core::{GUID, Owned},
};

use bgd_logic::records::{self, PowerRecord, PriorityRecord};

use crate::{game::ProcessIdentity, gui};

const POWER_FILE: &str = "power_plan.txt";
const PRIORITY_FILE: &str = "game_priority.txt";
const ULTIMATE: GUID = GUID::from_u128(0xe9a42b02_d5df_448d_aa00_03f14749eb61);
const HIGH: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);

pub(crate) fn on_ac_power() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.ACLineStatus == 1
}

pub(crate) fn power_high() -> Result<(), String> {
    if !on_ac_power() {
        return Ok(());
    }
    let original = active_scheme().ok_or("Performance: the power plan could not be read.")?;
    if original == HIGH || original == ULTIMATE {
        return Ok(());
    }
    let path =
        gui::recovery_file(POWER_FILE).ok_or("Performance: the recovery folder is unavailable.")?;
    if path.exists() {
        return Err(
            "Performance: restore the previous power plan before applying a new one.".to_owned(),
        );
    }
    let record = PowerRecord {
        original: original.to_u128(),
        applied: Some(HIGH.to_u128()),
    };
    gui::write_recovery(&path, &records::format_power(record))?;
    if unsafe { PowerSetActiveScheme(None, Some(ptr::from_ref(&HIGH))) } == ERROR_SUCCESS {
        Ok(())
    } else {
        let _ = fs::remove_file(path);
        Err("Performance: Windows would not switch to High Performance.".to_owned())
    }
}

/// Raises one verified game process. Call it for every process of the game (the
/// starting exe, the exe that actually runs, their helpers): each is recorded on
/// its own line, so `release_priority` can put every one of them back.
pub(crate) fn prioritize(identity: ProcessIdentity) -> Result<(), String> {
    let path = gui::recovery_file(PRIORITY_FILE)
        .ok_or("Game CPU priority: the recovery folder is unavailable.")?;
    raise(identity, &path)
}

fn raise(identity: ProcessIdentity, path: &Path) -> Result<(), String> {
    let process = unsafe {
        OpenProcess(
            PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            identity.pid,
        )
    }
    .map_err(|error| format!("Game CPU priority: {error}"))?;
    let process = unsafe { Owned::new(process) };
    if ProcessIdentity::from_handle(identity.pid, *process) != Some(identity) {
        return Ok(());
    }
    let original = unsafe { GetPriorityClass(*process) };
    if original == 0 {
        return Err("Game CPU priority: the current priority could not be read.".to_owned());
    }
    if ![
        IDLE_PRIORITY_CLASS.0,
        BELOW_NORMAL_PRIORITY_CLASS.0,
        NORMAL_PRIORITY_CLASS.0,
    ]
    .contains(&original)
    {
        return Ok(());
    }
    // Record first, so a crash between the two steps still restores the process.
    let previous = fs::read_to_string(path).unwrap_or_default();
    // A torn last line must not swallow the new record.
    let separator = if previous.is_empty() || previous.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let line = records::format_priority(PriorityRecord {
        pid: identity.pid,
        created: identity.created,
        original,
    });
    gui::write_recovery(path, &format!("{previous}{separator}{line}"))?;
    if let Err(error) = unsafe { SetPriorityClass(*process, ABOVE_NORMAL_PRIORITY_CLASS) } {
        if previous.is_empty() {
            let _ = fs::remove_file(path);
        } else {
            let _ = gui::write_recovery(path, &previous);
        }
        return Err(format!("Game CPU priority: {error}"));
    }
    Ok(())
}

/// Puts every raised game process back, one recovery line each. Processes that
/// exited, or whose priority changed since, are left alone. A line that cannot
/// be read is dropped (it could never be restored); a process Windows refused
/// to restore stays on disk for the next try.
pub(crate) fn release_priority() -> Result<(), String> {
    let Some(path) = gui::recovery_file(PRIORITY_FILE) else {
        return Ok(());
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Could not read {PRIORITY_FILE}: {error}")),
    };
    let (saved, malformed) = records::parse_priorities(&text);
    if malformed > 0 {
        crate::journal::error(&format!(
            "Game CPU priority: dropped {malformed} unreadable recovery line(s)."
        ));
    }
    let mut first_error = None;
    let retry: String = saved
        .into_iter()
        .filter(|&record| match restore_priority(record) {
            Ok(()) => false,
            Err(error) => {
                first_error.get_or_insert(error);
                true
            }
        })
        .map(records::format_priority)
        .collect();
    if retry.is_empty() {
        fs::remove_file(&path)
            .map_err(|error| format!("Could not clear {PRIORITY_FILE}: {error}"))?;
    } else {
        gui::write_recovery(&path, &retry)?;
    }
    first_error.map_or(Ok(()), Err)
}

fn restore_priority(record: PriorityRecord) -> Result<(), String> {
    let PriorityRecord {
        pid,
        created,
        original,
    } = record;
    let identity = ProcessIdentity { pid, created };
    let process = match unsafe {
        OpenProcess(
            PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    } {
        Ok(process) => unsafe { Owned::new(process) },
        Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(()),
        Err(error) => return Err(format!("Could not restore game CPU priority: {error}")),
    };
    if ProcessIdentity::from_handle(pid, *process) != Some(identity) {
        return Ok(());
    }
    match unsafe { GetPriorityClass(*process) } {
        0 => Err("Could not read the game’s priority during restore.".to_owned()),
        current if current == ABOVE_NORMAL_PRIORITY_CLASS.0 => {
            unsafe { SetPriorityClass(*process, PROCESS_CREATION_FLAGS(original)) }
                .map_err(|error| format!("Could not restore game CPU priority: {error}"))
        }
        // A priority changed by the user or game since then stays in effect.
        _ => Ok(()),
    }
}

/// Puts the power plan back. An unreadable record is set aside as `.bad`: kept,
/// it would block every later boost (`power_high` refuses while it exists).
pub(crate) fn release_power() -> Result<(), String> {
    let Some(path) = gui::recovery_file(POWER_FILE) else {
        return Ok(());
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Could not read {POWER_FILE}: {error}")),
    };
    let Some(record) = records::parse_power(&text) else {
        let bad = bgd_logic::quarantine_path(&path);
        let _ = fs::rename(&path, &bad);
        return Err(format!(
            "The power plan recovery record was unreadable and was set aside as {}. Check the power plan in Windows settings.",
            bad.display()
        ));
    };
    let current = active_scheme().ok_or("Could not read the power plan during restore.")?;
    let high = [HIGH.to_u128(), ULTIMATE.to_u128()];
    if records::power_should_restore(record, current.to_u128(), &high) {
        let original = GUID::from_u128(record.original);
        if unsafe { PowerSetActiveScheme(None, Some(ptr::from_ref(&original))) } != ERROR_SUCCESS {
            return Err("Windows could not restore the original power plan.".to_owned());
        }
    }
    fs::remove_file(&path).map_err(|error| format!("Could not clear {POWER_FILE}: {error}"))
}

pub(crate) fn release() -> Result<(), String> {
    let priority = release_priority();
    priority.and(release_power())
}

fn active_scheme() -> Option<GUID> {
    let mut scheme = ptr::null_mut();
    if unsafe { PowerGetActiveScheme(None, &mut scheme) } != ERROR_SUCCESS || scheme.is_null() {
        return None;
    }
    let guid = unsafe { *scheme };
    let _ = unsafe { LocalFree(Some(HLOCAL(scheme.cast()))) };
    Some(guid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_active_power_plan_can_be_read() {
        assert!(active_scheme().is_some());
    }

    /// The launcher and the exe it starts are both raised, then both put back.
    #[test]
    fn every_game_process_is_raised_and_restored() {
        use std::process::{Command, Stdio};
        let spawn = || {
            Command::new("ping")
                .args(["-n", "30", "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        };
        let (mut launcher, mut game) = (spawn(), spawn());
        let class = |pid| {
            let process =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.unwrap();
            let process = unsafe { Owned::new(process) };
            unsafe { GetPriorityClass(*process) }
        };
        let before = class(game.id());
        let path = std::env::temp_dir().join(format!("bg-priority-{}.txt", launcher.id()));
        for child in [&launcher, &game] {
            raise(ProcessIdentity::read(child.id()).unwrap(), &path).unwrap();
        }
        let record = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_file(&path);
        let raised = (class(launcher.id()), class(game.id()));
        let restored = records::parse_priorities(&record)
            .0
            .into_iter()
            .map(restore_priority)
            .collect::<Vec<_>>();
        let after = (class(launcher.id()), class(game.id()));
        let _ = (launcher.kill(), game.kill());

        assert_eq!(record.lines().count(), 2);
        assert_eq!(
            raised,
            (ABOVE_NORMAL_PRIORITY_CLASS.0, ABOVE_NORMAL_PRIORITY_CLASS.0)
        );
        assert!(restored.iter().all(Result::is_ok));
        assert_eq!(after, (before, before));
    }
}

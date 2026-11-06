//! Temporary game CPU priority and optional AC-only power tuning.

use std::{fs, ptr};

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
    gui::write_recovery(&path, &format!("{} {}", encode(original), encode(HIGH)))?;
    if unsafe { PowerSetActiveScheme(None, Some(ptr::from_ref(&HIGH))) } == ERROR_SUCCESS {
        Ok(())
    } else {
        let _ = fs::remove_file(path);
        Err("Performance: Windows would not switch to High Performance.".to_owned())
    }
}

pub(crate) fn prioritize(identity: ProcessIdentity) -> Result<(), String> {
    release_priority()?;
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
    let path = gui::recovery_file(PRIORITY_FILE)
        .ok_or("Game CPU priority: the recovery folder is unavailable.")?;
    gui::write_recovery(
        &path,
        &format!("{} {} {original}", identity.pid, identity.created),
    )?;
    if let Err(error) = unsafe { SetPriorityClass(*process, ABOVE_NORMAL_PRIORITY_CLASS) } {
        let _ = fs::remove_file(path);
        return Err(format!("Game CPU priority: {error}"));
    }
    Ok(())
}

pub(crate) fn release_priority() -> Result<(), String> {
    restore_record(PRIORITY_FILE, |text| {
        let mut fields = text.split_whitespace();
        let malformed = || "Game CPU priority: invalid recovery record.".to_owned();
        let pid = fields
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or_else(malformed)?;
        let created = fields
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or_else(malformed)?;
        let original = fields
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or_else(malformed)?;
        if ![
            IDLE_PRIORITY_CLASS.0,
            BELOW_NORMAL_PRIORITY_CLASS.0,
            NORMAL_PRIORITY_CLASS.0,
        ]
        .contains(&original)
        {
            return Err(malformed());
        }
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
    })
}

pub(crate) fn release_power() -> Result<(), String> {
    restore_record(POWER_FILE, |text| {
        let mut fields = text.split_whitespace();
        let original = fields
            .next()
            .and_then(decode)
            .ok_or("Invalid power plan recovery record.")?;
        let current = active_scheme().ok_or("Could not read the power plan during restore.")?;
        let unchanged = match fields.next() {
            Some(applied) => decode(applied) == Some(current),
            // Older releases recorded only the original plan.
            None => current == HIGH || current == ULTIMATE,
        };
        if unchanged
            && unsafe { PowerSetActiveScheme(None, Some(ptr::from_ref(&original))) }
                != ERROR_SUCCESS
        {
            return Err("Windows could not restore the original power plan.".to_owned());
        }
        Ok(())
    })
}

pub(crate) fn release() -> Result<(), String> {
    let priority = release_priority();
    priority.and(release_power())
}

fn restore_record(
    name: &str,
    restore: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    let Some(path) = gui::recovery_file(name) else {
        return Ok(());
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Could not read {name}: {error}")),
    };
    restore(&text)?;
    fs::remove_file(path).map_err(|error| format!("Could not clear {name}: {error}"))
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
    use super::*;

    #[test]
    fn power_plans_round_trip() {
        assert_eq!(decode(&encode(HIGH)), Some(HIGH));
        assert_eq!(decode(&encode(ULTIMATE)), Some(ULTIMATE));
        assert_eq!(decode("not a guid"), None);
        assert!(active_scheme().is_some());
    }
}

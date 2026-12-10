//! Small rules about launching: Unreal Engine game layouts, the login entry's
//! command line and which refresh rate to try first.

use std::path::{Path, PathBuf};

/// Where a standard Unreal root launcher (`Game.exe`) keeps the real game:
/// `Game/Binaries/Win64/Game-Win64-Shipping.exe` next to it. Whether that file
/// exists is for the caller to check.
pub fn unreal_shipping_candidate(exe: &Path) -> Option<PathBuf> {
    let stem = exe.file_stem()?.to_str()?;
    let dir = exe.parent()?;
    Some(
        dir.join(stem)
            .join("Binaries")
            .join("Win64")
            .join(format!("{stem}-Win64-Shipping.exe")),
    )
}

/// Whether `exe` is an Unreal shipping build in its usual
/// `…/Binaries/Win64/…-Win64-Shipping.exe` place (any letter case).
pub fn is_unreal_shipping_exe(exe: &Path) -> bool {
    let named = exe.file_stem().is_some_and(|stem| {
        stem.to_string_lossy()
            .to_ascii_lowercase()
            .ends_with("-win64-shipping")
    });
    let parent = exe.parent();
    let in_win64 = parent
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case("Win64"));
    let in_binaries = parent
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case("Binaries"));
    named && in_win64 && in_binaries
}

const QUOTE: u16 = b'"' as u16;
const SPACE: u16 = b' ' as u16;
const TAB: u16 = b'\t' as u16;

/// The program part of a Windows command line, as UTF-16 (the login entry's
/// registry value). A quoted program ends at its closing quote, which must be
/// followed by nothing or a space; an unquoted one ends at the first space or
/// tab. Text after a NUL is ignored. An unclosed quote or an empty program is
/// unreadable.
pub fn command_executable(command: &[u16]) -> Option<&[u16]> {
    let command = command.split(|unit| *unit == 0).next().unwrap_or_default();
    let executable = if command.first() == Some(&QUOTE) {
        let closing = command[1..].iter().position(|unit| *unit == QUOTE)? + 1;
        if command
            .get(closing + 1)
            .is_some_and(|unit| *unit != SPACE && *unit != TAB)
        {
            return None;
        }
        &command[1..closing]
    } else {
        let end = command
            .iter()
            .position(|unit| *unit == SPACE || *unit == TAB)
            .unwrap_or(command.len());
        &command[..end]
    };
    (!executable.is_empty()).then_some(executable)
}

/// The order to try refresh rates for a Gaming resolution: the current rate
/// first when the monitor offers it there, then the others as listed.
pub fn refresh_order(rates: &[u32], current: u32) -> Vec<u32> {
    rates
        .contains(&current)
        .then_some(current)
        .into_iter()
        .chain(rates.iter().copied().filter(|&rate| rate != current))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn program(text: &str) -> Option<String> {
        command_executable(&wide(text)).map(String::from_utf16_lossy)
    }

    #[test]
    fn the_program_is_read_from_a_command_line() {
        assert_eq!(
            program(r#""C:\Program Files\BGD\app.exe" --minimized"#).as_deref(),
            Some(r"C:\Program Files\BGD\app.exe")
        );
        assert_eq!(
            program(r#""C:\a b\app.exe""#).as_deref(),
            Some(r"C:\a b\app.exe")
        );
        assert_eq!(
            program("C:\\Tools\\app.exe\t--minimized").as_deref(),
            Some(r"C:\Tools\app.exe")
        );
        assert_eq!(
            program(r"C:\Tools\app.exe").as_deref(),
            Some(r"C:\Tools\app.exe")
        );
    }

    #[test]
    fn unreadable_command_lines_have_no_program() {
        assert_eq!(program(r#""C:\never closed.exe"#), None);
        assert_eq!(program(r#""C:\app.exe"--flag"#), None);
        assert_eq!(program(r#""""#), None);
        assert_eq!(program(""), None);
        assert_eq!(program(" app.exe"), None);
    }

    #[test]
    fn text_after_a_nul_is_ignored() {
        let mut command = wide(r"C:\app.exe");
        command.push(0);
        command.extend(wide(" junk"));
        assert_eq!(
            command_executable(&command)
                .map(String::from_utf16_lossy)
                .as_deref(),
            Some(r"C:\app.exe")
        );
    }

    #[test]
    fn unreal_shipping_builds_are_recognized_in_their_usual_place() {
        assert!(is_unreal_shipping_exe(Path::new(
            "Games/MXGP/MXGP/Binaries/Win64/MXGP-Win64-Shipping.exe"
        )));
        assert!(is_unreal_shipping_exe(Path::new(
            "g/binaries/win64/game-win64-shipping.EXE"
        )));
        assert!(!is_unreal_shipping_exe(Path::new(
            "g/Binaries/Win32/game-Win64-Shipping.exe"
        )));
        assert!(!is_unreal_shipping_exe(Path::new(
            "g/Win64/game-Win64-Shipping.exe"
        )));
        assert!(!is_unreal_shipping_exe(Path::new(
            "g/Binaries/Win64/game.exe"
        )));
    }

    #[test]
    fn a_root_launcher_points_at_its_shipping_build() {
        let found = unreal_shipping_candidate(Path::new("Games/MXGP/MXGP.exe")).unwrap();
        assert_eq!(
            found,
            Path::new("Games/MXGP/MXGP/Binaries/Win64/MXGP-Win64-Shipping.exe")
        );
        assert!(is_unreal_shipping_exe(&found));
    }

    #[test]
    fn the_current_refresh_rate_is_tried_first_when_offered() {
        assert_eq!(refresh_order(&[60, 144, 165], 144), [144, 60, 165]);
        assert_eq!(refresh_order(&[60, 120], 144), [60, 120]);
        assert!(refresh_order(&[], 60).is_empty());
    }
}

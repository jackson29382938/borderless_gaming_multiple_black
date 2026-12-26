//! The global restore hotkey as the user types it ("Ctrl+Alt+G") and as
//! `RegisterHotKey` wants it (modifier flags and a virtual-key code).

use std::fmt;

pub const DEFAULT_RESTORE_HOTKEY: &str = "Ctrl+Alt+G";

/// Win32 `MOD_*` flags.
const MOD_ALT: u32 = 0x1;
const MOD_CONTROL: u32 = 0x2;
const MOD_SHIFT: u32 = 0x4;
const MOD_WIN: u32 = 0x8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    /// `A` to `Z`, stored uppercase.
    Letter(u8),
    /// `0` to `9`.
    Digit(u8),
    /// `F1` to `F24`.
    Function(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: Key,
}

impl Hotkey {
    /// The `RegisterHotKey` modifier flags, without `MOD_NOREPEAT`.
    pub fn modifiers(self) -> u32 {
        [
            (self.alt, MOD_ALT),
            (self.ctrl, MOD_CONTROL),
            (self.shift, MOD_SHIFT),
            (self.win, MOD_WIN),
        ]
        .into_iter()
        .filter(|&(on, _)| on)
        .fold(0, |flags, (_, flag)| flags | flag)
    }

    /// The Win32 virtual-key code: letters and digits are their ASCII code,
    /// `VK_F1` is 0x70.
    pub fn virtual_key(self) -> u32 {
        match self.key {
            Key::Letter(letter) => u32::from(letter),
            Key::Digit(digit) => u32::from(b'0' + digit),
            Key::Function(number) => 0x6F + u32::from(number),
        }
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
            (self.win, "Win+"),
        ] {
            if on {
                formatter.write_str(name)?;
            }
        }
        match self.key {
            Key::Letter(letter) => write!(formatter, "{}", char::from(letter)),
            Key::Digit(digit) => write!(formatter, "{digit}"),
            Key::Function(number) => write!(formatter, "F{number}"),
        }
    }
}

/// Reads "Ctrl+Alt+G", case and spaces ignored. It needs Ctrl, Alt or Win:
/// Shift alone or no modifier would take a key away from typing.
pub fn parse_hotkey(text: &str) -> Result<Hotkey, String> {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    let mut key = None;
    let parts: Vec<&str> = text.split('+').map(str::trim).collect();
    if parts.iter().any(|part| part.is_empty()) {
        return Err(format!(
            "\"{text}\" is not a hotkey. Write it like Ctrl+Alt+G."
        ));
    }
    for part in parts {
        let upper = part.to_ascii_uppercase();
        let flag = match upper.as_str() {
            "CTRL" | "CONTROL" => &mut ctrl,
            "ALT" => &mut alt,
            "SHIFT" => &mut shift,
            "WIN" | "WINDOWS" => &mut win,
            _ => {
                if key.is_some() {
                    return Err(format!("\"{text}\" names more than one key."));
                }
                key = Some(parse_key(&upper).ok_or_else(|| {
                    format!(
                        "\"{part}\" is not a supported key. Use a letter, a digit or F1 to F24."
                    )
                })?);
                continue;
            }
        };
        if *flag {
            return Err(format!("\"{text}\" repeats {part}."));
        }
        *flag = true;
    }
    let key = key.ok_or_else(|| format!("\"{text}\" has no key after the modifiers."))?;
    if !(ctrl || alt || win) {
        return Err(
            "A hotkey needs Ctrl, Alt or Win, so it does not take a key away from typing."
                .to_owned(),
        );
    }
    Ok(Hotkey {
        ctrl,
        alt,
        shift,
        win,
        key,
    })
}

fn parse_key(upper: &str) -> Option<Key> {
    let bytes = upper.as_bytes();
    match bytes {
        [letter @ b'A'..=b'Z'] => Some(Key::Letter(*letter)),
        [digit @ b'0'..=b'9'] => Some(Key::Digit(digit - b'0')),
        [b'F', rest @ ..] if !rest.is_empty() && rest.len() <= 2 => {
            let number: u8 = std::str::from_utf8(rest).ok()?.parse().ok()?;
            (1..=24).contains(&number).then_some(Key::Function(number))
        }
        _ => None,
    }
}

/// Whether the global hotkey should be held: always in Gaming Mode, and in
/// Desktop Mode only when the user opted in to starting Gaming Mode with it.
pub fn hotkey_wanted(gaming: bool, enters_gaming: bool) -> bool {
    gaming || enters_gaming
}

/// Whether a press switches modes. In Gaming Mode it always restores; in
/// Desktop Mode only with the opt-in, and never while a switch is under way.
pub fn press_switches_mode(gaming: bool, enters_gaming: bool, switching: bool) -> bool {
    !switching && (gaming || enters_gaming)
}

/// The saved hotkey, or the default when the saved text no longer parses.
pub fn restore_hotkey_or_default(saved: &str) -> Hotkey {
    parse_hotkey(saved).unwrap_or_else(|_| default_restore_hotkey())
}

pub fn default_restore_hotkey() -> Hotkey {
    Hotkey {
        ctrl: true,
        alt: true,
        shift: false,
        win: false,
        key: Key::Letter(b'G'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_parses_to_ctrl_alt_g() {
        let hotkey = parse_hotkey(DEFAULT_RESTORE_HOTKEY).unwrap();
        assert_eq!(hotkey, default_restore_hotkey());
        assert_eq!(hotkey.modifiers(), MOD_CONTROL | MOD_ALT);
        assert_eq!(hotkey.virtual_key(), u32::from(b'G'));
        assert_eq!(hotkey.to_string(), "Ctrl+Alt+G");
    }

    #[test]
    fn spelling_is_forgiving_and_the_label_is_normalized() {
        let hotkey = parse_hotkey(" shift + control+ alt +f9 ").unwrap();
        assert_eq!(hotkey.to_string(), "Ctrl+Alt+Shift+F9");
        assert_eq!(hotkey.virtual_key(), 0x78);
        assert_eq!(hotkey.modifiers(), MOD_CONTROL | MOD_ALT | MOD_SHIFT);
        let win = parse_hotkey("Windows+3").unwrap();
        assert_eq!(win.to_string(), "Win+3");
        assert_eq!(win.virtual_key(), u32::from(b'3'));
        assert_eq!(win.modifiers(), MOD_WIN);
        assert_eq!(parse_hotkey("ctrl+f24").unwrap().virtual_key(), 0x87);
        assert_eq!(parse_hotkey("alt+f1").unwrap().virtual_key(), 0x70);
    }

    #[test]
    fn hotkeys_that_would_steal_typing_or_are_malformed_are_refused() {
        for text in [
            "",
            "G",
            "Shift+G",
            "Ctrl+",
            "+G",
            "Ctrl+Alt",
            "Ctrl+Ctrl+G",
            "Ctrl+G+H",
            "Ctrl+F0",
            "Ctrl+F25",
            "Ctrl+Esc",
            "Ctrl+Space",
            "Ctrl+é",
            "Ctrl+Alt+GG",
        ] {
            assert!(parse_hotkey(text).is_err(), "{text:?} should be refused");
        }
    }

    #[test]
    fn the_hotkey_only_starts_gaming_mode_when_opted_in() {
        assert!(hotkey_wanted(true, false));
        assert!(hotkey_wanted(false, true));
        assert!(!hotkey_wanted(false, false));
        assert!(press_switches_mode(true, false, false));
        assert!(!press_switches_mode(false, false, false));
        assert!(press_switches_mode(false, true, false));
        assert!(!press_switches_mode(false, true, true));
        assert!(!press_switches_mode(true, false, true));
    }

    #[test]
    fn a_broken_saved_hotkey_falls_back_to_the_default() {
        assert_eq!(
            restore_hotkey_or_default("nonsense"),
            default_restore_hotkey()
        );
        assert_eq!(restore_hotkey_or_default("Alt+F10").to_string(), "Alt+F10");
    }

    #[test]
    fn every_label_parses_back_to_the_same_hotkey() {
        for text in ["Ctrl+Alt+G", "Win+Shift+Z", "Alt+0", "Ctrl+Shift+F12"] {
            let hotkey = parse_hotkey(text).unwrap();
            assert_eq!(parse_hotkey(&hotkey.to_string()).unwrap(), hotkey);
        }
    }
}

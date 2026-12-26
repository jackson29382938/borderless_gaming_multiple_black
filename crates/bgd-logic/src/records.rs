//! The small text files a crash leaves behind so the next start can undo what
//! Gaming Mode changed. Every parser here skips what it cannot read instead of
//! failing the whole file, so one bad line never strands the others.

/// A rectangle as `left top right bottom`, the order Win32 `RECT` uses.
pub type RectRecord = [i32; 4];

/// One `left top right bottom` line per rectangle (`work-area.txt`, `taskbar.txt`).
pub fn format_rects(rects: &[RectRecord]) -> String {
    rects
        .iter()
        .map(|[left, top, right, bottom]| format!("{left} {top} {right} {bottom}\n"))
        .collect()
}

/// Lines that are not exactly four integers, or that describe an empty or
/// inverted rectangle, are skipped.
pub fn parse_rects(text: &str) -> Vec<RectRecord> {
    text.lines()
        .filter_map(|line| {
            let mut numbers = line.split_whitespace().map(str::parse::<i32>);
            let rect = [
                numbers.next()?.ok()?,
                numbers.next()?.ok()?,
                numbers.next()?.ok()?,
                numbers.next()?.ok()?,
            ];
            let [left, top, right, bottom] = rect;
            (numbers.next().is_none() && right > left && bottom > top).then_some(rect)
        })
        .collect()
}

/// A frozen process: pid and creation time (`suspended.txt`).
pub type FrozenRecord = (u32, u64);

pub fn format_frozen(frozen: &[FrozenRecord]) -> String {
    frozen
        .iter()
        .map(|(pid, stamp)| format!("{pid} {stamp}\n"))
        .collect()
}

/// Pid 0 is the idle process and is never frozen, so such a line is junk.
pub fn parse_frozen(text: &str) -> Vec<FrozenRecord> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid: u32 = fields.next()?.parse().ok()?;
            let stamp: u64 = fields.next()?.parse().ok()?;
            (fields.next().is_none() && pid != 0).then_some((pid, stamp))
        })
        .collect()
}

/// A process whose CPU priority was raised (`game_priority.txt`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PriorityRecord {
    pub pid: u32,
    pub created: u64,
    /// The Win32 priority class to put back.
    pub original: u32,
}

/// `IDLE_PRIORITY_CLASS`, `BELOW_NORMAL_PRIORITY_CLASS` and `NORMAL_PRIORITY_CLASS`:
/// the only classes the app raises from, so the only ones it may restore to.
pub const RESTORABLE_PRIORITIES: [u32; 3] = [0x40, 0x4000, 0x20];

pub fn format_priority(record: PriorityRecord) -> String {
    format!("{} {} {}\n", record.pid, record.created, record.original)
}

/// The readable records, and how many lines were not. A malformed line can
/// never be restored, so it is dropped rather than kept forever.
pub fn parse_priorities(text: &str) -> (Vec<PriorityRecord>, usize) {
    let mut records = Vec::new();
    let mut malformed = 0;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match parse_priority(line) {
            Some(record) if !records.contains(&record) => records.push(record),
            Some(_) => {}
            None => malformed += 1,
        }
    }
    (records, malformed)
}

fn parse_priority(line: &str) -> Option<PriorityRecord> {
    let mut fields = line.split_whitespace();
    let record = PriorityRecord {
        pid: fields.next()?.parse().ok()?,
        created: fields.next()?.parse().ok()?,
        original: fields.next()?.parse().ok()?,
    };
    (fields.next().is_none() && RESTORABLE_PRIORITIES.contains(&record.original)).then_some(record)
}

/// The power plan before Gaming Mode and the one it applied (`power_plan.txt`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PowerRecord {
    pub original: u128,
    /// Older releases recorded only the original plan.
    pub applied: Option<u128>,
}

pub fn format_power(record: PowerRecord) -> String {
    match record.applied {
        Some(applied) => format!("{:032x} {applied:032x}", record.original),
        None => format!("{:032x}", record.original),
    }
}

pub fn parse_power(text: &str) -> Option<PowerRecord> {
    let mut fields = text.split_whitespace();
    let original = parse_guid(fields.next()?)?;
    let applied = match fields.next() {
        Some(field) => Some(parse_guid(field)?),
        None => None,
    };
    fields
        .next()
        .is_none()
        .then_some(PowerRecord { original, applied })
}

fn parse_guid(text: &str) -> Option<u128> {
    (text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| u128::from_str_radix(text, 16).ok())
        .flatten()
}

/// Whether to put the original plan back. Only when the plan the app applied is
/// still active: a plan the user picked since stays in effect.
pub fn power_should_restore(record: PowerRecord, current: u128, high_plans: &[u128]) -> bool {
    match record.applied {
        Some(applied) => applied == current,
        None => high_plans.contains(&current),
    }
}

/// A window Gaming Mode minimized, with the placement to give it back
/// (`window-layout.txt`). The pid and creation time prove after a restart that
/// the handle still belongs to the same program.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowRecord {
    pub hwnd: u64,
    pub pid: u32,
    pub created: u64,
    pub flags: u32,
    pub show_cmd: u32,
    pub min: (i32, i32),
    pub max: (i32, i32),
    pub normal: RectRecord,
}

/// One line per window, topmost first.
pub fn format_windows(windows: &[WindowRecord]) -> String {
    windows
        .iter()
        .map(|w| {
            let [left, top, right, bottom] = w.normal;
            format!(
                "{} {} {} {} {} {} {} {} {} {left} {top} {right} {bottom}\n",
                w.hwnd, w.pid, w.created, w.flags, w.show_cmd, w.min.0, w.min.1, w.max.0, w.max.1
            )
        })
        .collect()
}

/// Lines that are not exactly thirteen numbers, or name handle or pid 0, are skipped.
pub fn parse_windows(text: &str) -> Vec<WindowRecord> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let mut next = || fields.next();
            let record = WindowRecord {
                hwnd: next()?.parse().ok()?,
                pid: next()?.parse().ok()?,
                created: next()?.parse().ok()?,
                flags: next()?.parse().ok()?,
                show_cmd: next()?.parse().ok()?,
                min: (next()?.parse().ok()?, next()?.parse().ok()?),
                max: (next()?.parse().ok()?, next()?.parse().ok()?),
                normal: [
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                    next()?.parse().ok()?,
                ],
            };
            (next().is_none() && record.hwnd != 0 && record.pid != 0).then_some(record)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects_round_trip() {
        let rects = [[0, 0, 3440, 1392], [-1920, -40, 0, 1040]];
        assert_eq!(parse_rects(&format_rects(&rects)), rects);
        assert_eq!(format_rects(&[]), "");
    }

    #[test]
    fn bad_rect_lines_are_skipped_without_losing_the_good_ones() {
        let text = "0 0 3440 1392\n\
                    garbage\n\
                    1 2 3\n\
                    1 2 3 4 5\n\
                    10 10 5 20\n\
                    10 10 20 10\n\
                    99999999999 0 1 1\n\
                    \r\n\
                    -1920 0 0 1080\r\n";
        assert_eq!(parse_rects(text), [[0, 0, 3440, 1392], [-1920, 0, 0, 1080]]);
    }

    #[test]
    fn frozen_lists_round_trip_and_skip_junk() {
        let frozen = [(1234, 133_000_000_000_000_000), (8, 1)];
        assert_eq!(parse_frozen(&format_frozen(&frozen)), frozen);
        assert_eq!(
            parse_frozen("0 5\n12 x\n13\n14 15 16\n  20   21  \n"),
            [(20, 21)]
        );
    }

    #[test]
    fn priority_records_round_trip() {
        let record = PriorityRecord {
            pid: 4321,
            created: 133_444_555_666_777_888,
            original: 0x20,
        };
        assert_eq!(
            parse_priorities(&format_priority(record)),
            (vec![record], 0)
        );
    }

    #[test]
    fn malformed_priority_lines_are_counted_and_dropped() {
        let text = "1 2 32\n\
                    oops\n\
                    3 4 128\n\
                    5 6\n\
                    7 8 16384 9\n\
                    \n\
                    10 11 64\n";
        let (records, malformed) = parse_priorities(text);
        assert_eq!(records.iter().map(|r| r.pid).collect::<Vec<_>>(), [1, 10]);
        assert_eq!(malformed, 4);
    }

    #[test]
    fn a_priority_appended_twice_is_restored_once() {
        let line = "1 2 32\n";
        let (records, _) = parse_priorities(&format!("{line}{line}"));
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn only_raisable_priorities_are_restored() {
        // HIGH (0x80) and REALTIME (0x100) were never raised by the app.
        assert!(parse_priority("1 2 128").is_none());
        assert!(parse_priority("1 2 256").is_none());
        for class in RESTORABLE_PRIORITIES {
            assert!(parse_priority(&format!("1 2 {class}")).is_some());
        }
    }

    const BALANCED: u128 = 0x381b4222_f694_41f0_9685_ff5bb260df2e;
    const HIGH: u128 = 0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c;
    const ULTIMATE: u128 = 0xe9a42b02_d5df_448d_aa00_03f14749eb61;

    #[test]
    fn power_records_round_trip_in_both_formats() {
        let both = PowerRecord {
            original: BALANCED,
            applied: Some(HIGH),
        };
        assert_eq!(parse_power(&format_power(both)), Some(both));
        let old = PowerRecord {
            original: BALANCED,
            applied: None,
        };
        assert_eq!(parse_power(&format_power(old)), Some(old));
        assert_eq!(format_power(old).len(), 32);
    }

    #[test]
    fn corrupt_power_records_are_refused() {
        for text in [
            "",
            "   ",
            "xyz",
            "381b4222f69441f09685ff5bb260df2",
            "381b4222f69441f09685ff5bb260df2e 8c5e7fda",
            "381b4222f69441f09685ff5bb260df2e 8c5e7fdae8bf4a969a85a6e23a8c635c extra",
            "+381b4222f69441f09685ff5bb260df2",
        ] {
            assert_eq!(parse_power(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_plan_is_put_back_only_if_the_app_still_owns_it() {
        let record = PowerRecord {
            original: BALANCED,
            applied: Some(HIGH),
        };
        assert!(power_should_restore(record, HIGH, &[HIGH, ULTIMATE]));
        assert!(!power_should_restore(record, ULTIMATE, &[HIGH, ULTIMATE]));
        let old = PowerRecord {
            original: BALANCED,
            applied: None,
        };
        assert!(power_should_restore(old, ULTIMATE, &[HIGH, ULTIMATE]));
        assert!(!power_should_restore(old, BALANCED, &[HIGH, ULTIMATE]));
    }

    #[test]
    fn window_records_round_trip_and_skip_junk() {
        let window = WindowRecord {
            hwnd: 0x0004_0a3c,
            pid: 9120,
            created: 133_900_000_000_000_000,
            flags: 2,
            show_cmd: 1,
            min: (-32000, -32000),
            max: (-1, -1),
            normal: [-1920, 40, -200, 1000],
        };
        let other = WindowRecord {
            hwnd: 77,
            show_cmd: 2,
            ..window
        };
        let text = format_windows(&[window, other]);
        assert_eq!(parse_windows(&text), [window, other]);
        let junk = format!(
            "0 1 2 3 4 5 6 7 8 9 10 11 12\n1 0 2 3 4 5 6 7 8 9 10 11 12\n1 2 3\nx\n{text}1 2 3 4 5 6 7 8 9 10 11 12 13 14\n"
        );
        assert_eq!(parse_windows(&junk), [window, other]);
    }
}

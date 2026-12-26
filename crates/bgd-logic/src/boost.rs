//! The Gaming Mode boost loop's decisions. Every two seconds the desktop crate
//! resolves the game's processes, then asks these what to do about them.

/// Follows the game's window owner between polls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameWatch<T> {
    /// The last process seen owning the game's window.
    pub observed: Option<T>,
    /// Polls in a row on which that process was gone.
    pub missing_polls: u8,
}

impl<T> Default for GameWatch<T> {
    fn default() -> Self {
        Self {
            observed: None,
            missing_polls: 0,
        }
    }
}

/// What one poll found out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchTick<T> {
    /// The same owner as last time, with no gap: safe to act on (auto-freeze).
    pub stable: bool,
    /// The game process still running, even minimized and windowless.
    pub running: Option<T>,
    /// The game quit: Gaming Mode should end.
    pub gone: bool,
}

/// Polls in a row without the game before it counts as quit. One missed poll
/// is often a loading screen swapping windows or a busy process table.
pub const GONE_AFTER_POLLS: u8 = 2;

impl<T: Copy + PartialEq> GameWatch<T> {
    /// `owner` is this poll's window owner. `observed_alive` tells whether the
    /// previously observed process still exists; it is only consulted when
    /// there is no owner, so the caller may skip that check otherwise.
    pub fn tick(&mut self, owner: Option<T>, observed_alive: bool) -> WatchTick<T> {
        let stable = owner.is_some() && owner == self.observed && self.missing_polls == 0;
        let mut gone = false;
        if let Some(owner) = owner {
            self.observed = Some(owner);
            self.missing_polls = 0;
        } else if self.observed.is_some() && !observed_alive {
            self.missing_polls = self.missing_polls.saturating_add(1);
            gone = self.missing_polls >= GONE_AFTER_POLLS;
        }
        let running = owner.or(self.observed.filter(|_| owner.is_none() && observed_alive));
        WatchTick {
            stable,
            running,
            gone,
        }
    }
}

/// Auto-freeze gets one turn per game, once the game's window has settled. The
/// caller marks the turn taken even when it then finds apps the user already
/// froze, so resuming those later does not trigger a surprise freeze.
pub fn auto_freeze_due(enabled: bool, already_applied: bool, stable: bool) -> bool {
    enabled && !already_applied && stable
}

/// The high-performance plan is wanted while the game runs on AC power. Returns
/// the new wish only when it differs from the last one applied.
pub fn power_change(last: Option<bool>, running: bool, on_ac: bool) -> Option<bool> {
    let wanted = running && on_ac;
    (last != Some(wanted)).then_some(wanted)
}

/// Priority boosts are handed back once the game has no processes left.
pub fn release_priority_due(family_empty: bool, tuned_empty: bool) -> bool {
    family_empty && !tuned_empty
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settled_window_is_stable_and_a_new_one_is_not() {
        let mut watch = GameWatch::default();
        let first = watch.tick(Some(7), false);
        assert!(!first.stable);
        assert_eq!(first.running, Some(7));
        assert!(watch.tick(Some(7), false).stable);
        // A launcher handing its window to the real game starts over.
        assert!(!watch.tick(Some(9), false).stable);
        assert!(watch.tick(Some(9), false).stable);
    }

    #[test]
    fn a_minimized_game_keeps_running_without_a_window() {
        let mut watch = GameWatch::default();
        watch.tick(Some(7), false);
        let tick = watch.tick(None, true);
        assert_eq!(tick.running, Some(7));
        assert!(!tick.gone);
        assert!(!tick.stable);
        assert_eq!(watch.missing_polls, 0);
    }

    #[test]
    fn the_game_counts_as_quit_after_two_polls_without_it() {
        let mut watch = GameWatch::default();
        watch.tick(Some(7), false);
        let once = watch.tick(None, false);
        assert!(!once.gone);
        assert_eq!(once.running, None);
        assert!(watch.tick(None, false).gone);
    }

    #[test]
    fn a_window_coming_back_clears_the_count_but_waits_one_poll_to_be_stable() {
        let mut watch = GameWatch::default();
        watch.tick(Some(7), false);
        watch.tick(None, false);
        let back = watch.tick(Some(7), false);
        assert!(!back.stable);
        assert!(!back.gone);
        assert_eq!(watch.missing_polls, 0);
        assert!(watch.tick(Some(7), false).stable);
        watch.tick(None, false);
        assert!(!watch.tick(Some(7), false).gone);
    }

    #[test]
    fn nothing_seen_yet_is_never_quit() {
        let mut watch: GameWatch<u32> = GameWatch::default();
        for _ in 0..5 {
            let tick = watch.tick(None, false);
            assert!(!tick.gone);
            assert_eq!(tick.running, None);
        }
    }

    #[test]
    fn auto_freeze_waits_for_a_stable_window_and_runs_once() {
        assert!(auto_freeze_due(true, false, true));
        assert!(!auto_freeze_due(false, false, true));
        assert!(!auto_freeze_due(true, true, true));
        assert!(!auto_freeze_due(true, false, false));
    }

    #[test]
    fn the_power_plan_changes_only_when_the_wish_does() {
        assert_eq!(power_change(None, true, true), Some(true));
        assert_eq!(power_change(Some(true), true, true), None);
        assert_eq!(power_change(Some(true), true, false), Some(false));
        assert_eq!(power_change(Some(true), false, true), Some(false));
        assert_eq!(power_change(Some(false), false, false), None);
        assert_eq!(power_change(None, false, true), Some(false));
    }

    #[test]
    fn priority_is_released_only_after_boosting_something() {
        assert!(release_priority_due(true, false));
        assert!(!release_priority_due(true, true));
        assert!(!release_priority_due(false, false));
    }
}

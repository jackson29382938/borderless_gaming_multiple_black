# Changelog

## Unreleased (after 3.2.1)

### New

- **Configurable restore hotkey.** Application behavior → Restore hotkey. The
  default is still Ctrl+Alt+G. Ctrl, Alt or Win (Shift optional) plus a letter,
  digit or F1–F24. A combination another app owns is reported as soon as you
  enter it.
- **Optional: the hotkey also starts Gaming Mode** with the selected game (off
  by default).
- **Tray:** the tooltip names the mode and the restore hotkey; saved games read
  "Gaming Mode for ⟨game⟩" and the selected one has a check mark; the restore
  item shows the hotkey.
- **Desktop look is restored as it was:** hidden desktop icons stay hidden and a
  solid colour background comes back, instead of always icons on and a picture.

### Fixed

- Corrupt settings are no longer silently reset and overwritten; the old text is
  kept in `gui-settings.bad.ron` and the error is shown.
- Recovery files: one bad line in `game_priority.txt` no longer blocks every
  start; a corrupt `power_plan.txt` no longer blocks the power boost forever;
  torn or malformed records are skipped.
- A crash or restart during Gaming Mode no longer leaves the minimized windows
  minimized (`window-layout.txt`).
- After a restart, the saved frame goes back to the game window itself, not to an
  overlay or splash window of the same process.
- A game in a folder like `C:\WindowsGames` was mistaken for a Windows launcher
  and not followed.
- Screen-area covers hide when the Gaming monitor is unplugged or changes, and
  the desktop resolution is no longer applied to a stand-in monitor.
- A failed process snapshot no longer drops the game; helpers started in the
  same clock tick as the game count as part of it; the borderless undo and the
  taskbar record survive more Windows failures.
- A game that quits during the switch animation now ends Gaming Mode afterwards.
- The tray's **Quit** is no longer ignored while Freeze, Quit other apps or Free
  up memory runs: it happens when that finishes. Quit during the button
  animation cancels the switch instead of launching the game first.
- A crash mid-switch is finished on the next start (`switching.txt`).
- Debug-build panics restore the desktop; `app.log` stays valid JSON.

### Changed

- Free up memory, Freeze other apps and Auto-freeze run in the background, so
  the window no longer stalls; mode switches wait for them.
- Every error shown in the window is written to `app.log` once, and repeated
  errors are not stacked. A pending resolution change logs its reason.
- The taskbar auto-hide state is read at most every two seconds instead of on
  every frame.

### Not changed, on purpose

- Games are not started suspended (`CREATE_SUSPENDED`) to join the job object
  earlier: the gain is microseconds, and anti-cheat drivers treat a suspended
  start as an injection pattern.

### Development

- `bgd-logic` holds the settings model and migrations, every recovery-file
  parser, hotkey parsing, launch rules, launcher hand-off and window placement
  (behind a `Desktop` trait, tested with a fake), the boost loop's decisions and the mode-switch rules;
  `cargo test -p bgd-logic` runs them on any OS.
- The Windows unit tests also run under Wine after a cross build.
- `docs/TESTING.md` is a manual Windows 11 smoke-test checklist.

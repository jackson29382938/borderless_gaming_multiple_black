# Manual smoke test (Windows 11)

The unit tests cover the decisions (`cargo test -p bgd-logic` on any OS, the
Windows tests under Wine or Windows). They cannot drive the tray, a real game,
Explorer or a monitor being unplugged. Run this list on a real Windows 11
machine before a release. It takes about 30 minutes. The PR numbers say which
change each step checks.

## Setup

- A release build: `cargo build --release --package win11-borderless-gaming-desktop`.
- A game, or any windowed app as a stand-in, saved as a profile. For the
  launcher steps, also a `.lnk` shortcut to a game that a launcher starts.
- A second monitor, if you have one, for the display steps.
- Data folder open in Explorer: `%APPDATA%\win11-borderless-gaming-desktop\data\`.
  Watch `app.log` there; every error the window shows should also appear in it.

## 1. Mode switch and restore

- [ ] Enter Gaming Mode with the game selected. The game starts borderless on
      the chosen monitor; resolution, audio, taskbar and primary display change
      as configured.
- [ ] Leave Gaming Mode with the button. Everything goes back, and the game
      window gets its title bar and old size back.
- [ ] Quit the game while in Gaming Mode. Desktop Mode comes back on its own
      within a few seconds (#2, #17).
- [ ] Minimize the game (don't quit it) for 10 seconds. Gaming Mode stays on (#17).
- [ ] Quit the game during the switch animation. Desktop Mode returns once the
      switch finishes (#2).

## 2. Desktop look (#6)

- [ ] Hide desktop icons and set a solid colour background. Enter and leave
      Gaming Mode: icons stay hidden and the colour comes back.
- [ ] With a picture background and icons shown, the same round trip keeps both.

## 3. Crash recovery (#1, #2, #7, #13)

- [ ] With **Minimize open windows** on, enter Gaming Mode, then end the app in
      Task Manager. Start it again: Desktop Mode is restored, and the minimized
      windows come back where they were.
- [ ] Enter Gaming Mode with a game that shows an overlay or launcher window
      next to its main window. End the app in Task Manager, start it again and
      leave Gaming Mode: the game window itself (not the overlay) gets its frame
      back (#13).
- [ ] With **Freeze other apps** used, end the app in Task Manager and restart:
      frozen apps resume.
- [ ] Taskbar position and auto-hide are back after the restart.

## 4. Corrupt and missing files (#4)

- [ ] Quit the app, write garbage into `app.ron`, start it. The defaults load,
      a notice names `gui-settings.bad.ron`, and that file holds the old text.
- [ ] Write garbage into `mode-state.ron`. It is renamed `mode-state.ron.bad`
      and an error is shown.
- [ ] While Gaming Mode boosts the game, end the app in Task Manager and add a
      junk line to `game_priority.txt`. Start the app: the junk line is
      dropped and logged, the rest is restored, and the next start is quiet.

## 5. Displays (#5)

- [ ] Enter Gaming Mode with a Centered or Top screen area, then unplug the
      Gaming monitor (or switch its input). The black covers disappear within
      a second; reconnect and they come back.
- [ ] With the saved Gaming monitor unplugged, enter Gaming Mode. A notice says
      another monitor was used instead.
- [ ] Unplug it during Gaming Mode and leave Gaming Mode. The app says
      "Reconnect the Gaming Mode display…" and offers **Retry resolution**
      instead of resizing another monitor. Retry twice while unplugged:
      `app.log` has the reason once (#18). Reconnect and retry: it finishes.

## 6. Tray (#8, #10)

- [ ] Hover the tray icon in each mode. The tooltip names the mode, and in
      Gaming Mode the restore hotkey.
- [ ] Saved games read "Gaming Mode for ⟨game⟩" and the selected one has a
      check mark. Select another game in the window: the mark moves. Click a
      tray game: it is selected and Gaming Mode starts.
- [ ] In Gaming Mode the restore item reads "Restore Desktop Mode (⟨keys⟩)".

## 7. Hotkey (#8, #11, #12)

- [ ] Ctrl+Alt+G over the running game restores the desktop.
- [ ] Application behavior → Restore hotkey: enter `ctrl + shift + f12`. It is
      saved as `Ctrl+Shift+F12` and the button, tray item and tooltip show it.
      The new keys work in Gaming Mode; the old ones no longer do.
- [ ] Enter `Shift+A` or `Ctrl+Alt+Q+W`. A clear error appears and the field
      goes back to the saved value.
- [ ] Register the same combination in another app (e.g. a PowerToys shortcut)
      and enter it. The app says it is in use, in Desktop Mode, right away.
- [ ] Turn on **The hotkey also starts Gaming Mode with the selected game**. In
      Desktop Mode the hotkey starts Gaming Mode for the checked game; pressing
      it twice quickly does not bounce back. Turn it off: the hotkey does
      nothing in Desktop Mode.
- [ ] In Gaming Mode, turn that setting on and off a few times. No "in use"
      message appears and the hotkey still restores the desktop (#23).

## 8. Launchers (#13)

- [ ] A game installed under a folder whose name starts with "Windows" (for
      example `C:\WindowsGames\`) is followed like any other game: quitting
      it ends Gaming Mode.
- [ ] A `.lnk` profile through a launcher: the game is found, made borderless,
      and remembered for next time.

## 9. Other apps (#15)

- [ ] Open many apps, then **Free up memory**, **Freeze other apps** and
      **Resume frozen apps**. The window keeps repainting (no "Not responding")
      and shows a progress note, then the usual result.
- [ ] Start **Freeze other apps** and immediately press the restore hotkey. The
      note adds "The mode switch follows when this finishes.", the switch
      runs once the freeze is done, and Desktop Mode leaves no app frozen (#22).
- [ ] Start **Quit other apps** and pick **Quit** in the tray right away. The
      note adds "Quitting when this finishes."; when it is done, Desktop Mode
      is restored (if Gaming Mode was on) and the app closes (#27).
- [ ] Click **Activate Gaming Mode** and pick **Quit** in the tray during the
      button animation. The app closes without starting the game (#27).
- [ ] With **Auto-freeze** on, enter Gaming Mode. "Auto-freeze paused N apps."
      appears once the game window has settled.

## 10. Taskbar button (#16)

- [ ] In Gaming Mode with auto-hide on, **Show taskbar** appears under the mode
      button and toggles the taskbar. Turn auto-hide off in Windows Settings:
      the button disappears within about two seconds.

## 11. Logging (#7, #14)

- [ ] Cause an error (e.g. start a profile whose exe was deleted, twice). The
      banner shows it once, and `app.log` has a valid JSON line for it.

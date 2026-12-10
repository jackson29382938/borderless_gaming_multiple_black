<div align="center">
  <img
    src="https://raw.githubusercontent.com/syl20bnr/win11-borderless-gaming-desktop/refs/heads/main/crates/win11-borderless-gaming-desktop/assets/readme-logo-master.png"
    width="680"
    alt="Borderless Gaming Desktop logo"
  >

  <h1>Borderless Gaming Desktop</h1>

  <p><strong>The perfect gaming XP in one click.</strong></p>
  <p>Built for Ultrawide monitors: work wide, then game focused. 🎮</p>

  <p>
    <a href="https://github.com/syl20bnr/win11-borderless-gaming-desktop/releases/latest">
      <img src="https://img.shields.io/badge/Download_for_Windows-7062FF?style=for-the-badge&logo=windows11&logoColor=white" alt="Download for Windows">
    </a>
    <img src="https://img.shields.io/badge/Portable-no_installer-4ADE80?style=for-the-badge" alt="Portable application">
  </p>

  <p>
    <a href="https://github.com/syl20bnr/win11-borderless-gaming-desktop/releases/latest">
      <img src="https://img.shields.io/github/v/release/syl20bnr/win11-borderless-gaming-desktop?style=flat-square&color=7062FF" alt="Latest release">
    </a>
    <img src="https://img.shields.io/badge/Windows-11-0078D4?style=flat-square&logo=windows11&logoColor=white" alt="Windows 11">
    <a href="https://github.com/syl20bnr/win11-borderless-gaming-desktop/blob/main/LICENSE">
      <img src="https://img.shields.io/badge/license-GPL--3.0-4ADE80?style=flat-square" alt="GPL-3.0 license">
    </a>
    <a href="https://github.com/syl20bnr/win11-borderless-gaming-desktop/actions/workflows/ci.yml">
      <img src="https://github.com/syl20bnr/win11-borderless-gaming-desktop/actions/workflows/ci.yml/badge.svg" alt="Windows CI">
    </a>
  </p>
</div>

---

Borderless Gaming Desktop gives your Ultrawide Windows 11 battlestation two
loadouts: a comfortable **Desktop Mode** and a focused **Gaming Mode**. Pick a
Gaming resolution, choose your cleanup actions, and switch with one purple
button. It is portable, needs no installer, and changes nothing just because you
opened it.

### Ready, player one?

1. [Download the latest portable `.exe`](https://github.com/syl20bnr/win11-borderless-gaming-desktop/releases/latest).
2. Put it wherever you like and run it.
3. Choose your Gaming resolution and actions, then press **Activate gaming mode**.

<p align="center">
  <img
    src="https://raw.githubusercontent.com/syl20bnr/win11-borderless-gaming-desktop/refs/heads/main/crates/win11-borderless-gaming-desktop/assets/gui.png"
    width="531"
    alt="Borderless Gaming Desktop in Gaming Mode with gaming options, startup, and transparency controls"
  >
</p>

### Pick your loadout

Gaming Mode can:

- switch the monitor you pick (any connected display, primary by default) to your chosen resolution when **Change resolution** is checked
- shrink the picture to a smaller area of that monitor, centered, at the top, or anywhere you drag it (see [Screen area](#screen-area))
- make that monitor the Windows primary display (so overlays such as NVIDIA's show on the game's screen), then put the original primary back in Desktop Mode
- start a saved game, or take over one that is already open, and make its window borderless on that monitor
- return to Desktop Mode by itself when that game quits
- switch Windows to a chosen audio output device, then restore the previous output in Desktop Mode
- boost the game’s CPU priority, optionally freeze other apps and choose High Performance on AC (see [Game performance](#game-performance))
- auto-hide the taskbar
- hide desktop icons
- replace the wallpaper with solid black
- minimize open windows, then put each one back exactly as it was (see [Window layout](#window-layout))
- **Only affect the chosen monitor**: minimizing, freezing and quitting apps leave your other monitors alone

Gaming Mode switches on the moment you press the button; there is no countdown,
and no game is required. With no game selected it still applies every checked
action, so you can, for example, only shorten a monitor that a laptop partly
covers.

The window has two columns. The left one holds the game profile and Gaming Mode
options. The right one holds **Other apps**, with buttons that act on the
spot, in either mode, without starting Gaming Mode or a game: **Freeze other
apps**, **Quit other apps** and **Free up memory**, plus a **Keep open** list of the
running apps to spare (see [Freeze or quit other apps](#freeze-or-quit-other-apps)).
Below them are [Screen resolution](#screen-resolution) and **Application behavior**.

Each game gets a profile: press **New** (or drop the game's `.exe` onto the
window), choose its monitor, resolution, audio output and cleanup options, and
they are saved with the profile. A new profile's Gaming resolution starts at the
monitor's maximum (native) resolution. To use a game that is already running, pick it
from **Pick from open apps**. Next time, open the app, select the profile and
press the mode button. If the game is not running it starts; if it is, its
window is taken over, made borderless (the title bar and frame are removed, and
a maximized or minimized window is restored first), moved onto the chosen monitor
and brought in front of the black covers; it is never launched a second time.
Some games put their frame back while they load, so for the first minute
the borderless style is re-applied (a few times at most) when that happens.
A profile can also use a **shortcut** (`.lnk`) as its launcher: drop the shortcut
onto the window, or paste its path in the game field. This suits games started through
Steam or a script, such as a shortcut that runs `cmd /c start ... "Launch
Game.cmd"`. The app runs the shortcut, then watches for the windows that open
as a result (new, game-sized windows from processes that are not launchers or
Windows programs) and takes the game over like any other game. When a game opens
an add-on or tool window next to it, the game is the program that works
hardest: each second the app adds up its processor use (all of its processes)
and graphics-card use, and picks the program that is clearly busiest (at least
twice as busy as the next, after about 5 seconds of measuring), not the first or
biggest window. A lone window is taken after about 20 seconds, in case the game
is still on its way, and a close race after about 45 seconds. This can take a
minute or more while a launcher or Steam starts; it waits up to 5 minutes. The
game it finds is remembered per shortcut, so next time an already-open game is
taken over at once and never started twice. If the wrong window was found,
press **Forget** under the profile; if the game was already open the first time,
pick it once from **Pick from open apps**. A game that Steam starts is not a
child of the shortcut, so Gaming Mode ends when the game's own processes have
quit, not when the shortcut's process does.

Profiles can be edited only in Desktop Mode, and a saved monitor that is
unplugged falls back to the primary one. Games running as administrator cannot be
changed by this app unless it runs as administrator too; the app says so instead
of failing silently. Launcher stubs that
hand off to another process are not repositioned. Gaming Mode ends when the
game and everything it started has quit, so a stub that runs the real game
executable is followed; one that hands off to an unrelated launcher is not, and
you press **Restore desktop mode** yourself.

To leave Gaming Mode while the game is still running, press **Ctrl+Alt+G** from
anywhere (it works over a fullscreen game), or use the tray icon. The shortcut
is shown on the button and is only held while Gaming Mode is on; if another app
already owns it, the app says so, and the button and the tray still work.

The restore hotkey can be changed under **Application behavior → Restore
hotkey**: Ctrl, Alt or Win (Shift optional) plus a letter, a digit or F1–F24,
for example `Ctrl+Shift+F12`. A combination another app already owns is reported
as soon as you enter it.

Optionally (off by default), **The hotkey also starts Gaming Mode with the
selected game** makes the same combination switch into Gaming Mode from Desktop
Mode, with the game last selected in the window or the tray. The hotkey is then
held all the time, not only during Gaming Mode.

The primary-display switch only happens when the chosen monitor is not already
primary. It is checked with Windows before it is applied, keeps the monitors'
physical layout, and the original primary is remembered on disk so Desktop Mode
restores it even after a crash. Windows saves the new primary in its display
settings, so if the app is ever force-closed in Gaming Mode, open it again and
press **Restore desktop mode**.

Every action is optional. Launch the app first at your everyday resolution; that
becomes Desktop Mode. The selected Gaming resolution is remembered even when
**Change resolution** is unchecked, and choosing it does not apply it immediately.
Press **Restore desktop mode** to bring back the captured resolution and
reversible desktop settings, and your windows.

To change a monitor's resolution without any of this, use [Screen resolution](#screen-resolution).

Your loadout is saved automatically. **Application behavior** is a collapsed
section at the bottom of the right column; open it for sounds, start-at-login
behavior, minimized login launches, and window transparency.

### Screen area

Display drivers cannot place a lower resolution on a larger monitor, so the app
keeps the monitor's native mode and covers the rest in black. After checking
**Change resolution**, pick a **Position**:

- **Driver**: no emulation, Windows and the display driver decide
- **Centered**: the chosen size, in the middle both ways
- **Top**: the chosen size, at the top and centered across
- **Custom**: set `W`, `H`, `X` and `Y`, or drag the preview box to move it and
  its bottom-right corner to resize it

The same controls give you a custom size, so a laptop that covers the bottom of
an external monitor can be handled by choosing a shorter height at the top. The
game window is placed inside the area, maximized windows are held inside it, the
taskbar and the desktop work area move up with it (a taskbar on the bottom edge
sits at the bottom of the area, and one on the top or a side follows that edge),
and everything is put back in Desktop Mode, at exit, when the app stops on an
internal error, and at the next start after a crash. A taskbar you have set to
float is left where it is.

### Screen resolution

The **Screen resolution** section (open by default, in Desktop Mode only)
changes monitors on their own: no game and no other monitor is touched. It has
its own display picker, separate from the profile's. Each display starts at its
maximum (native) resolution in the picker; nothing changes until you press
**Apply**, and the app never changes a display just by being opened.

- Pick a display, then a resolution and refresh rate, or press **Native** for the
  monitor's own resolution, then press **Apply**
- Or choose a **Position** (see [Screen area](#screen-area)) and type or drag an
  exact custom size and place
- A 15 second **Keep** / **Revert** prompt follows, so a mode your screen cannot
  show never strands you; if you do nothing, it reverts
- Press **Save** to make the kept resolutions permanent: they are no longer
  tracked, so **Reset** and quitting leave them as they are, and the display is
  marked *(saved)*. Black screen-area covers only exist while the app runs, so
  they cannot be saved and always go away when it quits.
- **Make primary**, next to the display picker, makes the picked display the
  Windows primary display in one click (the taskbar, the desktop and overlays such
  as NVIDIA's move to it; it reads **Primary** and is off for the current one).
  Windows shifts every display to keep the primary at the top-left, so any
  black covers are put back on the new positions. It is off in Gaming Mode, which
  manages the primary display itself and gives the original back.
- Change one display, then pick the next from the list; changed ones are marked
  *(changed)*
- **Reset changed displays to native** puts the unsaved ones back at once, and
  **Reset unsaved displays to native on quit** (on by default) does the same when
  the app closes. Turn it off and a kept mode stays until you reset it.
- **Gaming Mode overrides these settings** (on by default) decides who wins when
  Gaming Mode starts. On, the displays changed here go back to native and Gaming
  Mode applies its own resolution and screen area. Off, a display you changed or
  saved here keeps the resolution and screen area you set, and Gaming Mode leaves
  that display's resolution alone (the game is placed inside your area).

### Window layout

**Minimize open windows** remembers every window before it minimizes anything:
where it was, how big, whether it was maximized, and the order they were
stacked. Desktop Mode puts each one back that way, and a window that was already
minimized stays minimized. Windows you opened during the game stay where they
are. The layout is also saved to disk, so a crash or restart during Gaming Mode
still brings the windows back. A window is only touched if it still belongs to
the same process. The app's own window is left alone.

### Freeze or quit other apps

**Freeze other apps**, **Quit other apps** and **Free up memory** work in either
mode. They protect the game, its launcher and verified related processes. For
example, a profile for MXGP26's launcher protects the separate process that owns
the game window. If the app cannot verify a game, it asks you to choose the
running game or confirm that no game is running.

- **Keep open** applies to both Freeze and Quit. Select the apps you want to keep
  and use **Refresh** to see newly opened apps. Saved entries remain visible
  while the app is closed. Windows essentials are protected automatically.
- **Freeze other apps** pauses eligible user apps and recognized background
  helpers. **Resume frozen apps** thaws them. Desktop Mode and startup recovery
  also resume apps recorded by Borderless Gaming. The list is saved before the
  first app is paused, so even a crash in the middle of freezing is recovered.
- **Quit other apps** sends the same close request as a window's close button.
  After 5 seconds it ends whatever is still running by force: apps showing a save
  prompt, apps that keep running in the tray, and recognized apps with no window.
  Unsaved work in those is lost, so put anything you need in **Keep open**. File
  Explorer windows are asked once and never forced. The result says how many
  closed by force and lists anything Windows would not let it end (such as
  elevated programs). Virtual desktops stay in place.
- **Only affect the chosen monitor** limits Freeze and Quit to that display.
  An app with windows on another display stays open, as do windowless helpers
  whose display cannot be determined.

### Game performance

- **Boost game CPU priority** temporarily raises the game to Above normal. That
  covers the exe you started, the exe that actually runs when a launcher hands
  off to it (such as `MXGP26.exe` starting `MXGP26-Win64-Shipping.exe`) and any
  helper they start later, found by process family rather than by name. Each
  process's previous priority is restored if it is still running when you leave
  Gaming Mode.
- **Auto-freeze other apps** is off by default. Turn it on per profile to freeze
  eligible apps once the game window is verified. It uses the same **Keep open**
  rules and resumes apps when the game exits or Desktop Mode returns.
- **High Performance on AC** is off by default. It uses the High Performance
  power plan while a verified game is running on external power. The original
  plan is restored on battery power or when the session ends.
- **Free up memory** is a manual action. It trims eligible apps' working sets,
  which can make those apps slower to respond when they need the memory again.

A software screen area retains the monitor's active resolution and refresh
rate. When Gaming Mode changes the driver resolution, it retains the refresh
rate if the driver supports it at that resolution. Otherwise, it uses the
highest validated rate. Desktop Mode restores the prior resolution and refresh
rate. Graphics quality, rendering scale and the frame cap stay under the
game's control.

### Two modes. One purple button.

|                | Desktop Mode 🖥️               | Gaming Mode 🎮                |
|----------------|--------------------------------|-------------------------------|
| **Resolution** | Captured Desktop resolution, or any one monitor changed on its own | Chosen Gaming resolution |
| **Audio output** | Previous output restored     | Chosen Gaming output          |
| **Taskbar**    | Original setting restored      | Auto-hide when selected; **Show taskbar** reveals it for a while |
| **Desktop**    | Icons and wallpaper restored   | Selected cleanup actions      |
| **Primary display** | Original primary restored | Chosen monitor                |
| **Other apps** | Running normally               | Manual Freeze or Quit, optional auto-freeze |
| **Game performance** | Normal power plan        | Optional CPU priority boost and AC power plan |

### Stays out of your way

- Closing the window or pressing `Alt+F4` hides the app in the system tray.
- The app has its own taskbar button and also floats free; a normal Windows minimize minimizes to the taskbar.
- Hovering the tray icon shows the mode and, when it is held, the restore hotkey.
- Left- or right-clicking the tray icon opens a menu: **Open**, every saved game
  as "Gaming Mode for ⟨game⟩" with a check mark on the selected one (click one to
  select that profile and start Gaming Mode; they are disabled while Gaming Mode
  is on), the mode switch (showing the restore hotkey in Gaming Mode), **Activate without resolution**,
  **Show taskbar** (Gaming Mode only: turns auto-hide off so you can use the
  taskbar, and back on when pressed again or when Desktop Mode returns), and
  **Quit**. The same **Show taskbar** button sits under the mode button.
- Double-clicking the tray icon opens the app.
- Only one instance runs; launching it again brings the existing window forward.

> [!TIP]
> **Quit** in the tray restores Desktop Mode first, then closes the app. If the
> restore fails, the app stays open so you can read the error and retry. A Quit
> picked while **Freeze**, **Quit other apps** or **Free up memory** is running
> happens as soon as that finishes.

### Where settings are saved

There is no separate config file to edit. Every choice in the window is the
configuration, and it is saved on its own.

On Windows the files live in:

```text
%APPDATA%\win11-borderless-gaming-desktop\data\
```

| File | What it holds |
| --- | --- |
| `app.ron` | Profiles, the selected game, Gaming options, the Keep open list, shortcut memory, sounds, startup and transparency |
| `mode-state.ron` | The mode that is on, so a crash can still be restored |
| `work-area.txt`, `taskbar.txt` | Screen-area recovery, removed once those are put back |
| `suspended.txt` | Apps frozen by Freeze, so they can be resumed after a crash |
| `game_priority.txt`, `power_plan.txt` | CPU priority and power-plan recovery |
| `switching.txt` | Present only while a mode switch is running, so a crash can finish restoring the desktop |
| `window-frame.txt` | The game window's previous frame, so Desktop Mode can put it back after a restart |
| `window-layout.txt` | Windows minimized by Gaming Mode, so they come back after a crash or restart |
| `gui-settings.bad.ron`, `*.bad` | Copies of a settings, mode-state or power-plan file that could not be read, kept for bug reports |
| `app.log` | JSON lines for bug reports. When it passes 256 KiB it is renamed to `app.log.1` |

Deleting `app.ron` starts over with the defaults. Leave the recovery files
alone while the app is running; the next start uses them to undo a crash.

## Build it yourself

Requirements: **Windows 11** and **Rust 1.94 or newer**.

Install the published crate:

```powershell
cargo install win11-borderless-gaming-desktop
```

Or build the repository:

```powershell
cargo build --release --package win11-borderless-gaming-desktop
```

The executable is written to:

```text
target/release/win11-borderless-gaming-desktop.exe
```

### Developer power-ups

Build and launch the app:

```powershell
cargo xtask run
```

Regenerate embedded media and icons:

```powershell
cargo xtask assets
```

Run the tests and repository checks before sending your build into ranked:

```powershell
cargo test -p bgd-logic
cargo test --workspace
cargo xtask check all
```

`cargo test -p bgd-logic` does not need Windows. It covers the mode-switch
steps, process family, monitor fallback, taskbar geometry, frame records, the
log file, the saved settings and `mode-state.ron` (versions, migrations and
corrupt files), every crash-recovery text file (`work-area.txt`, `taskbar.txt`,
`suspended.txt`, `game_priority.txt`, `power_plan.txt`, `window-layout.txt`),
hotkey parsing, the Gaming Mode boost loop (when the game counts as quit,
auto-freeze, the power plan), and launcher hand-off and window placement, which
run against a scripted fake desktop (`bgd_logic::desktop`) instead of Win32.

Before a release, run the manual Windows 11 checklist in
[docs/TESTING.md](docs/TESTING.md). Changes are listed in [CHANGELOG.md](CHANGELOG.md).

On Linux the Windows unit tests also run under Wine after a cross build:
`cargo test --target x86_64-pc-windows-gnu -p win11-borderless-gaming-desktop --no-run`,
then run the printed test exe with `wine`. Two tests need a real Windows
session (the active power plan and a process's parent) and fail under Wine.

`cargo xtask check all` covers formatting, strict Clippy, dependency auditing,
and typo checks. GitHub Actions runs build, Clippy and tests on `windows-latest`
for every push and pull request.

### License

Borderless Gaming Desktop is free software released under the [GNU General Public License v3.0 or later](LICENSE).

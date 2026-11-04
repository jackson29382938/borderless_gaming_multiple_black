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
- give the game high CPU and GPU priority, free memory from other programs and use the High Performance power plan (see [Game performance](#game-performance))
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
apps**, **Quit other apps** and **Free up memory**, plus a **Keep open when quitting** list of the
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
already owns it, the button and the tray still work.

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
and everything is put back in Desktop Mode, at exit, and at the next start after
a crash. A taskbar you have set to float is left where it is.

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
are, and the layout is kept in memory only, so it is lost if the app restarts
while a mode is on. The app's own window is left alone.

### Freeze or quit other apps

Both buttons work the moment you press them, in Desktop Mode or Gaming Mode.

**Your game is never touched**, even when the profile points at a launcher and the
game that actually runs is a different program. Freeze, Quit and Free up memory
all spare:

- the game Gaming Mode is following, and the selected profile's program
- every program running from the same install folder as the selected program
  (for example `MXGP26.exe` is a launcher and `MXGP26-Win64-Shipping.exe` is the
  game, in a subfolder), but never a whole drive
- everything those programs start, however deep
- any program working the graphics card hard (over 20% for a third of a second),
  which catches a game that is not selected at all

- **Freeze other apps** pauses every other app that has a window and keeps its
  memory, plus a short list of windowless programs that compete with a game for
  the disk, network and processor: cloud sync (OneDrive, Dropbox, Google Drive,
  iCloud, MEGA, Nextcloud, Syncthing), Adobe Creative Cloud helpers, updaters,
  Phone Link and animated wallpapers (Wallpaper Engine, Rainmeter). The button
  becomes **Resume frozen apps**; frozen apps also resume when
  Desktop Mode returns, when the app quits, and at the next start after a crash
  (a list of what was frozen is kept on disk). Gaming Mode no longer freezes
  anything by itself. The list is curated, not benchmarked, and a frozen sync
  client simply catches up afterwards. Some multiplayer games and anti-cheat
  tools dislike other programs being paused, so resume before you play online
  if that matters.
- **Quit other apps** asks every other app to close, as its own close button
  would: ordinary apps, File Explorer folder windows, Store apps such as
  Settings and apps on other virtual desktops. It waits up to five seconds and
  then lists what is still open. Game launchers, voice chat, capture and overlay
  tools, music apps, Windows system apps and your game are always spared. An app
  with unsaved work asks first, and one that hides in the tray when closed stays
  open, so it is named in the result. Programs in the **force-close list** (by
  default PulseSecure, Grok Bot, SystemSettings and Taskmgr, edited under **Keep
  open when quitting**) are ended outright after about two seconds if they are
  still running. With all displays selected, it also closes the extra virtual
  desktops, so every window ends up on the one that remains. Quitting cannot be
  undone.
- **Keep open when quitting** lists the apps that **Quit other apps** would close;
  tick the ones to spare (press **Refresh** after opening something new). When
  any are ticked the button reads **Quit all but kept**. The choice is saved, and
  it only applies to quitting, not to freezing.

With **Only affect the chosen monitor**, an app is touched only when every one
of its windows is on that monitor; an app with a window elsewhere is left alone,
since a process cannot be frozen or closed for one display alone. Windows
itself, launchers (Steam, Epic, EA, Ubisoft, Battle.net, GOG), voice chat,
capture and overlay tools, and your game are never touched. Only apps open at
the moment of the press are affected, and other virtual desktops are ignored.

### Game performance

**Maximize game performance** (on by default, in the Gaming Mode options) does
five things when Gaming Mode turns on:

- raises the game's CPU priority to High, now and again every few seconds so
  helper processes it starts later are covered too (Real-time is avoided on
  purpose: it can freeze the mouse, keyboard and audio)
- gives the game High priority with the graphics scheduler, so Windows serves
  its GPU work before other programs'
- opts the game out of Windows' efficiency throttling and timer-resolution limit
- frees memory from the other programs (see below)
- switches Windows to the High Performance power plan (or Ultimate Performance,
  if you have added it)

The power plan you had is written to disk first, and comes back when Desktop Mode
returns, when the app quits, and at the next start after a crash. A plan you
choose yourself in the meantime is left alone. The priorities stay High until the
game closes. It uses more power on a laptop, and the gain is usually small; the
bigger wins are usually **Freeze other apps** and **Quit other apps**.

**Free up memory** (a button under Freeze and Quit, also run when Gaming Mode
turns on) asks Windows to take back the memory that every other program is not
using right now, and reports how much is ready for the game before and after.
Nothing is closed and nothing is lost: a trimmed program loads what it needs
again from disk, so it can be a little slow for a moment when you switch back to
it. Launchers, voice chat, capture and overlay tools, Windows system apps and
the game are skipped. It only helps when memory is tight; with plenty
free it changes little, and the number right after can read low because Windows
counts trimmed memory a moment later.

What it cannot do: the graphics card's own memory (VRAM) cannot be cleared from
outside, and no tool can honestly claim to. What frees it is closing the
programs that use it, which is what **Quit other apps** does. Purging Windows'
standby memory and giving the game High disk priority both need administrator
rights, so they are not attempted.

### Two modes. One purple button.

|                | Desktop Mode 🖥️               | Gaming Mode 🎮                |
|----------------|--------------------------------|-------------------------------|
| **Resolution** | Captured Desktop resolution, or any one monitor changed on its own | Chosen Gaming resolution |
| **Audio output** | Previous output restored     | Chosen Gaming output          |
| **Taskbar**    | Original setting restored      | Auto-hide when selected; **Show taskbar** reveals it for a while |
| **Desktop**    | Icons and wallpaper restored   | Selected cleanup actions      |
| **Primary display** | Original primary restored | Chosen monitor                |
| **Other apps** | Running normally               | Frozen or quit by the buttons |
| **Game performance** | Normal power plan        | High CPU and GPU priority, memory freed, High Performance power plan |

### Stays out of your way

- Closing the window or pressing `Alt+F4` hides the app in the system tray.
- The app has its own taskbar button and also floats free; a normal Windows minimize minimizes to the taskbar.
- Left- or right-clicking the tray icon opens a menu: **Open**, every saved game
  (click one to select that profile and start Gaming Mode; they are disabled
  while Gaming Mode is on), the mode switch, **Activate without resolution**,
  **Show taskbar** (Gaming Mode only: turns auto-hide off so you can use the
  taskbar, and back on when pressed again or when Desktop Mode returns), and
  **Quit**. The same **Show taskbar** button sits under the mode button.
- Double-clicking the tray icon opens the app.
- Only one instance runs; launching it again brings the existing window forward.

> [!TIP]
> **Quit** closes the app without changing modes. Restore Desktop Mode first if
> you want your everyday setup back.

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
cargo test --workspace
cargo xtask check all
```

`cargo xtask check all` covers formatting, strict Clippy, dependency auditing,
and typo checks.

### License

Borderless Gaming Desktop is free software released under the [GNU General Public License v3.0 or later](LICENSE).

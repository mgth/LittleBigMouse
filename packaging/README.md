# Linux packaging

Distribution-agnostic assets live in `linux/`; per-distribution recipes get their
own directory (`arch/` for now).

| File | Installed as |
| --- | --- |
| `linux/littlebigmouse.desktop` | `/usr/share/applications/littlebigmouse.desktop` |
| `linux/99-littlebigmouse-uinput.rules` | `/usr/lib/udev/rules.d/99-littlebigmouse-uinput.rules` |
| `LittleBigMouse.Ui/LittleBigMouse.Ui.Avalonia/Assets/Icon/lbm_logo.svg` | `/usr/share/icons/hicolor/scalable/apps/littlebigmouse.svg` |
| `LittleBigMouse.Ui/LittleBigMouse.Ui.Avalonia/Assets/` | `/usr/lib/littlebigmouse/icons/` (read by `lbm-app`) |

## Install layout

Everything the app ships goes into a single directory, laid out like the Windows
installer's (`LittleBigMouse.Setup`):

```
/usr/lib/littlebigmouse/
    lbm-app                         the window (Rust, egui)
    lbm-agent                       resident process: profiles, engine, tray
    lbm-hook                        routing daemon, driven by the agent
    icons/                          the window's pictures (manufacturer logos, ...)
/usr/bin/littlebigmouse -> ../lib/littlebigmouse/lbm-app
```

This is not cosmetic: `lbm-app` starts the `lbm-agent` beside it when none
answers (`crates/lbm-app/src/session.rs`), the agent starts the `lbm-hook` beside
itself and finds `lbm-app` there for the tray's Open (`crates/lbm-agent/src/supervise.rs`),
and the window reads `icons/` beside itself (`icons_root`). None has a system-path
fallback, so the three binaries must stay siblings. The test patterns and the
screen overlays are `lbm-app` itself re-run with a host argument: there is no
`lbm-pattern` to ship any more. The tray icons are compiled into the agent.

The window is not resident (v6): it starts an agent when none answers and leaves
when the user closes it. The agent is what stays — it owns the tray icon and its
own XDG autostart entry, which it writes when the user asks for it, so the
package installs no autostart entry of its own.

The `/usr/bin` entry is a symlink rather than a wrapper script on purpose. Rust's
`std::env::current_exe()` reads `/proc/self/exe`, which resolves the symlink, so
every "beside me" lookup above still sees `/usr/lib/littlebigmouse/`. The agent
writes its autostart entry with the path it was started from, so a session
started through the symlink still points at a real binary.

### Upgrading from 5.x

The upgrade replaces every file, but a 5.x session that is running keeps its tray
UI and its hook alive from the deleted files: the new window does not recognise
the old one (another instance lock), and the new agent would connect to the old
hook, which still serves the same socket. The package's `post_upgrade` says so
when it upgrades from a version below 6.0.0: quit the 5.x tray (Exit), or log out
and back in, before opening 6.x.

Per-user state stays in `~/.config/LittleBigMouse/` and
`~/.local/share/LittleBigMouse/`.

## Arch Linux / AUR

`arch/` holds the exact content of the `littlebigmouse` AUR repository
(`PKGBUILD`, `.SRCINFO`, `littlebigmouse.install`).

`pkgver` must always name a tag that already contains this `packaging/` directory:
`package()` installs the `.desktop` entry and the udev rule from the checkout, not
from the AUR repository.

### First publication

```sh
git clone ssh://aur@aur.archlinux.org/littlebigmouse.git aur-littlebigmouse
cp packaging/arch/{PKGBUILD,.SRCINFO,littlebigmouse.install} aur-littlebigmouse/
cd aur-littlebigmouse && git add -A && git commit -m 'Initial import: littlebigmouse 5.5.2' && git push
```

The AUR account needs an SSH key registered at
<https://aur.archlinux.org/account/>; the repository is created by the first push.

### Every release

```sh
cd packaging/arch
# 1. bump pkgver to the new tag (and reset pkgrel to 1)
# 2. regenerate the metadata
makepkg --printsrcinfo > .SRCINFO
# 3. build it once from scratch, ideally in a clean chroot
makepkg -f            # or: extra-x86_64-build
# 4. copy the three files to the AUR clone, commit, push
```

Notes:

* Since v6 the package is Rust only: no .NET runtime, no HLab submodules. The
  recipe clones the `lbm-<version>` tag and builds the
  three binaries of the workspace in `rust/`.
* 6.x releases must stay out of the 5.x updaters' way: tag them `lbm-<version>`
  (not `v<version>`) **and** give the release a non-numeric title such as
  `LittleBigMouse 6.0.0`. The 5.6 updater parses the release title first and
  falls back to the tag only when that fails, so a release titled `6.0.0` would
  still be offered to 5.x installs whatever its tag.
* The window's GL context, keyboard map and display-server libraries are opened
  at run time (`dlopen`), so they are listed in `depends` by hand: `ldd` and
  namcap do not see them.

## Input permissions

The default Linux backend grabs the physical mice (`EVIOCGRAB` on
`/dev/input/event*`) and re-injects a corrected stream through a uinput virtual
pointer. That needs read access to `/dev/input/event*` (membership of the `input`
group) and write access to `/dev/uinput` (the shipped udev rule). Without both,
the daemon falls back to the XDG InputCapture portal or X11, which cannot
intercept crossings between adjacent outputs on KWin.

Adding a user to a group cannot be done from a package, so the Arch package
prints the `gpasswd -a "$USER" input` instruction on install.

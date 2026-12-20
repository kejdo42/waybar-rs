# waybar-rs

An independent, unofficial Rust port of [Waybar](https://github.com/Alexays/Waybar)
for **X11 and Wayland**, backed by the in-tree `waybar-engine` software
renderer. GTK, GDK, GdkPixbuf and GPU rendering are not used.

- **Waybar-compatible configuration** — JSONC configs, multi-bar arrays, `include`,
  per-output matching, GTK CSS selectors/cascade, icons, tooltips, popup menus,
  SNI tray, workspaces/taskbar, sliders and the standard module formats.
- **Native X11 backend** — EWMH docks, `_NET_WM_STRUT_PARTIAL`, ARGB32 visuals,
  MIT-SHM uploads, RandR output discovery, X11 event loop and clipboard.
- **Native Wayland backend** — `zwlr_layer_shell_v1` panels, `wl_shm` software
  buffers, `wl_seat`/`wl_pointer` input, `wl_output`/`zxdg_output_manager_v1`
  output discovery, layer margins/exclusive zones, sets of per-output bars and
  overlay popups for tooltips and menus.
- **Hyprland modules** — native IPC implementations of `hyprland/workspaces`,
  `hyprland/window`, `hyprland/windowcount`, `hyprland/language` and
  `hyprland/submap`, including Hyprland 0.57's Lua dispatch protocol.
- **In-tree engine** — DOM arena, GTK-CSS preprocessor/parser/cascade, taffy
  flexbox layout, tiny-skia rasterization, cosmic-text/swash shaping, SVG/PNG
  icon rasterization and animation/transition support.
- **Software-only, low-memory** — the bar runs without GTK4/GDK; the renderer
  and both X11/Wayland surfaces live in `engine/`.

The binary is named `waybar-rs` (so `btop`/`top`/`pgrep` show `waybar-rs`) and
installs a `waybar` compatibility symlink for existing launch scripts.

> **Project status:** broad Waybar configuration compatibility is implemented,
> but this is not a promise of exact 1:1 behavior on every configuration.
> See [Compatibility](#compatibility) for known limitations and
> [`CHANGELOG.md`](CHANGELOG.md) for release history.

## Requirements

- Linux with an X11 session (`DISPLAY` set) or a Wayland compositor supporting
  `zwlr_layer_shell_v1` (e.g. Hyprland, Sway, River; `WAYLAND_DISPLAY` set).
- Rust **1.89** or newer (MSRV required by locked dependencies).
- Runtime libraries: `glib2`, `glibc`, `gcc-libs`, `fontconfig` (`fc-match`),
  `libpulse`, `libpipewire`, `systemd-libs` (for the journald socket/logind).
- Build tools: Cargo/rustc, a C compiler/clang with libclang, `pkg-config`.

On Arch Linux:

```bash
sudo pacman -S --needed base-devel rust clang pkgconf glib2 libpulse libpipewire systemd-libs fontconfig
```

Optional runtime tools depending on enabled modules: `upower`,
`power-profiles-daemon`, `bluez`, `iproute2`, `iw`, `libjack` (`pipewire-jack`
or `jack2`) for the `jack` module, `python`, a Nerd Font / Font Awesome font,
and `pipewire-pulse` for PulseAudio compatibility.

On Debian/Ubuntu the development packages are:

```bash
sudo apt install cargo clang pkg-config \
  libglib2.0-dev libudev-dev libpulse-dev libpipewire-0.3-dev libclang-dev
```

## Installation

### Arch Linux (AUR)

The AUR files live in [`packaging/aur/`](packaging/aur/). Once the package is
submitted to the AUR:

```bash
yay -S waybar-rs
```

The package installs:

- `/usr/bin/waybar-rs` and the `/usr/bin/waybar` compatibility symlink
- default `/etc/xdg/waybar/{config.jsonc,style.css}` (tracked as backup files)
- helper scripts in `/usr/share/waybar/custom_modules/`
- `waybar-rs.service` user unit (plus a `waybar.service` alias)
- `waybar-rs.desktop`, man pages and license/attribution files

### Build from source

```bash
cargo build --release --locked
sudo install -Dm755 target/release/waybar-rs /usr/local/bin/waybar-rs
sudo ln -sf /usr/local/bin/waybar-rs /usr/local/bin/waybar
```

Optional default resources and integration files:

```bash
# Only install the default config/style if you do not already have one.
[ -e /etc/xdg/waybar/config.jsonc ] || sudo install -Dm644 resources/config.jsonc /etc/xdg/waybar/config.jsonc
[ -e /etc/xdg/waybar/style.css ] || sudo install -Dm644 resources/style.css /etc/xdg/waybar/style.css
sudo install -Dm755 resources/custom_modules/mediaplayer.py /usr/share/waybar/custom_modules/mediaplayer.py
sudo install -Dm644 resources/custom_modules/power_menu.xml /usr/share/waybar/custom_modules/power_menu.xml
sudo install -Dm644 resources/waybar-rs.service /usr/lib/systemd/user/waybar-rs.service
sudo ln -sf waybar-rs.service /usr/lib/systemd/user/waybar.service
sudo install -Dm644 resources/waybar-rs.desktop /usr/share/applications/waybar-rs.desktop
```

## Usage

`waybar-rs` searches the same locations as Waybar:

- configuration: `$XDG_CONFIG_HOME/waybar/`, `~/.config/waybar/`,
  `~/waybar/`, `/etc/xdg/waybar/` (`config` or `config.jsonc`)
- stylesheet: the same directories (`style.css`, and appearance-specific
  `style-light.css` / `style-dark.css` when present)

```bash
waybar-rs                              # use standard config/style lookup
waybar-rs -c my-config -s my-style.css
waybar-rs -c config.jsonc -b main
waybar-rs --log-level debug
waybar-rs --version
```

Useful options: `-c/--config`, `-s/--style`, `-l/--log-level`,
`-b/--bar`, `-v/--version`, `-h/--help`. See `man waybar-rs` and
`man waybar` (configuration reference).

### Autostart and systemd

The package does not enable autostart automatically. Choose one:

- **systemd user unit** (recommended when your X11 session activates
  `graphical-session.target`):

  ```bash
  systemctl --user enable --now waybar-rs.service
  ```

  The unit sets `Type=simple`, restarts on failure and uses `SIGUSR2` for
  `systemctl --user reload waybar-rs.service`.

- **XDG autostart**: copy `resources/waybar-rs.desktop` to
  `~/.config/autostart/waybar-rs.desktop` and set the `Exec=` path to your
  installed binary (`/usr/bin/waybar-rs` or `/usr/local/bin/waybar-rs`).

Existing user configuration is never modified by the package or the program.

### Signals

```bash
pkill -USR1 -x waybar-rs   # toggle bar visibility (default; configurable)
pkill -USR2 -x waybar-rs   # reload config and stylesheet in place
pkill -INT  -x waybar-rs   # quit cleanly
```

`on-sigusr1` and `on-sigusr2` support `show`, `hide`, `toggle`, `reload` and
`noop`, matching Waybar. Under systemd, logs use the journald native socket
when `JOURNAL_STREAM` points to the process's stderr.

## Compatibility

- **X11 and Wayland.** Wayland uses a native `zwlr_layer_shell_v1` surface and
  `wl_shm` buffers. Hyprland compositor modules (`hyprland/workspaces`,
  `hyprland/window`, `hyprland/windowcount`, `hyprland/language`,
  `hyprland/submap`) use Hyprland's IPC sockets natively, including the 0.57
  Lua-based dispatch protocol. Other Wayland-only compositor modules are mapped
  to equivalents where possible or disabled with a warning; bar options such as
  `blur` have no effect.
- Wayland tooltips and menus are rendered as overlay layer surfaces positioned
  against the output origin with `exclusive_zone(-1)`, so other bars' reserved
  areas do not shift them. Hidden popups are unmapped rather than parked
  offscreen, and are remapped through a fresh configure cycle on open. Vertical
  bars place tooltips and menus beside the bar. Menus dismiss on pointer leave
  and consume outside clicks on the bar (Wayland layer surfaces do not provide
  pointer grabs); native `xdg_popup` grabs are a possible future refinement.
- CSS support covers the properties Waybar themes use in practice:
  `@define-color`, `@import`, color functions, borders, radii, padding,
  margins, fonts, text shadows, gradients, transitions/keyframes, sliders,
  `background-image: url(...)` with size/position/repeat, and physical units.
  Remaining CSS gaps include `background-origin`/`background-attachment`
  details, `border-image`, `outline`, `-gtk-icon-shadow` and
  `font-feature-settings`.
- Missing external `@import` files and missing generated color files are
  reported and skipped rather than crashing the bar. A module panic is logged
  and isolated instead of taking down the whole process.
- The default config references packaged helper scripts under
  `/usr/share/waybar/custom_modules/`; source installs should copy those files
  as shown above if they use the shipped config.

Tests live in `tests/` and `engine/` and run with
`cargo test --workspace --locked`.

Known limitations:
- Wayland-only compositor modules other than the native Hyprland set map to X11
  behavior where possible or are disabled.
- MPRIS uses D-Bus signals with a periodic fallback poll; MPD uses polling
  rather than idle events. GTK theme defaults and exact Pango shaping metrics
  are approximated, and `cava` is a no-op without `libcava`.
- Multi-output RandR/Wayland hotplug, offset monitor layouts and mixed DPI
  scaling are implemented and VM-tested for Wayland layer-shell outputs;
  negative-coordinate layouts are not exhaustively verified on all compositor
  setups. Wayland HiDPI scaling currently renders at logical size without
  integer/fractional-scale buffer scaling.
- `hyprland/workspaces` `workspace-taskbar` mode is not implemented yet;
  enabling it logs a warning and falls back to text window rewrites.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

The repository is a Cargo workspace with two packages: the root `waybar-rs`
package (library modules + `waybar-rs` binary) and `engine/` (`waybar-engine`).
See [`CONTRIBUTING.md`](CONTRIBUTING.md) for guidelines, sanitization rules for
community configs and packaging notes.

## License and attribution

MIT — see [`LICENSE`](LICENSE). This is an independent, unofficial port derived
from [Waybar](https://github.com/Alexays/Waybar) (MIT); see [`NOTICE`](NOTICE)
for upstream attribution and the non-affiliation statement.

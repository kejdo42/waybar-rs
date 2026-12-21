# Changelog

All notable changes to waybar-rs are documented here. This project follows
semantic versioning once public releases begin.

## [Unreleased]

### Fixed
- X11 output geometry changes (RandR mode/CRTC updates) now resize existing
  bars, reapply monitor bounds and refresh EWMH struts instead of leaving
  stale windows behind.
- X11 `window` validates `_NET_ACTIVE_WINDOW` against `_NET_CLIENT_LIST` and
  window types, so a stale active-window hint after the last client closes no
  longer leaves the module stuck in a solo/active state.
- X11 `wlr/taskbar` minimize requests now synchronize the short-lived X11
  connection before closing, ensuring the window manager receives the EWMH
  request reliably.
- X11 keyboard/language module negotiates XKB 1.0 on its connection, resolves
  group-name atoms with `GetAtomName`, tracks external layout switches and
  supports `next_layout` through locked XKB group cycling.
- Label layout overflow checks include text natural size plus CSS padding and
  borders, fixing blank or clipped labels in bars with large label padding.
- CSS parsing recovers valid rules after malformed or unclosed blocks instead
  of discarding the rest of the stylesheet.
- Popup menus dismiss on Escape on both backends: X11 grabs the keyboard while
  a menu is visible and releases it on every close path, while Wayland binds
  `wl_keyboard` and enables exclusive keyboard interactivity only for a mapped
  menu surface.
- Line graphs skip the degenerate single-sample area fill, avoiding repeated
  tiny-skia warnings during startup/refresh.

## [0.3.0] - 2026-12-21

### Added
- Native Wayland backend for `waybar-engine` using `zwlr_layer_shell_v1`,
  `wl_shm` software buffers, `wl_seat`/`wl_pointer`, `wl_output` and
  `zxdg_output_manager_v1`: layer/margin/exclusive-zone placement, per-output
  selection, output enumeration, role modes and input passthrough.
- Wayland surface events integrated into the GLib main loop, software buffer
  swizzling, frame presentation, client-side output hotplug polling and
  `WAYLAND_DISPLAY` autodetection with X11 fallback.
- Native Hyprland modules over the Hyprland IPC request/event sockets:
  `hyprland/workspaces` (formats, persistent workspaces, window rewrites,
  special workspaces, sorting, urgent state, click/scroll actions, scroll
  cycling), `hyprland/window`, `hyprland/windowcount`,
  `hyprland/language` (XKB evdev layouts, per-layout formats and tooltips) and
  `hyprland/submap`.
- Wayland overlays for tooltips and popup menus, including output-local
  popup positioning relative to output edges (`exclusive_zone(-1)`) so other
  bars' reserved areas do not shift popups, menu action execution,
  pointer-leave dismissal and outside-click consumption. Vertical bars place
  tooltips and menus beside the bar instead of covering it.
- Hyprland 0.57 Lua dispatch support (`hl.dsp.focus`,
  `hl.dsp.workspace.toggle_special`, relative workspace selector mapping) in
  addition to the legacy dispatch protocol.
- VM-tested Wayland/Hyprland integration with layer surfaces, per-module
  updates, tooltips, menus, workspace clicks and wheel scrolling.

### Fixed
- Hyprland IPC requests now read incrementally with a longer socket timeout,
  keep partial replies, and do not cache a failed Lua protocol probe, avoiding
  lost workspace dispatches under load.
- Wayland popups now truly unmap while hidden (`wl_surface.attach(None)`) and
  remap through a fresh configure roundtrip, eliminating parked ghost layer
  surfaces and stray input capture across outputs; stale pointer-leave events
  no longer dismiss a newly remapped or expanded submenu.
- Wayland SHM buffers use a bounded four-slot pool with stale-slot reuse and
  frame dropping instead of growing without limit on resize; event polling
  handles `EINTR` and `POLLHUP`/`POLLERR`/`POLLNVAL` without busy-looping.
- Wayland output setup accepts only current modes, preserves logical xdg-output
  positions, generates unique fallback output names, requires layer-shell v2+,
  and fails with an error when an explicitly configured output is missing.
- Layer configure events with zero dimensions keep the live surface size, and
  popup remapping no longer commits unchanged layer properties twice.
- Hyprland modules preserve their last state when IPC queries fail transiently
  instead of flashing empty values, and panics in event listener callbacks are
  isolated and logged rather than killing the listener thread.
- `hyprland/workspaces` now matches upstream workspace identity/kind parsing,
  named and special `special:`/`name:` selectors, sorting of numbered and named
  workspaces, active special-workspace focus, persistent placeholder matching,
  urgent pruning, tooltip escaping/defaults, supported click counts, bar scroll
  priority and window-rewrite grouping. Anchored workspace CSS classes resolve
  against the module node, and window-taskbar-less configs fall back cleanly.
- `hyprland/window` keeps an unchanged app class without churn, validates
  special workspace names, and handles empty formats with icon-only or tooltip
  rendering; `hyprland/windowcount` keeps state on failed queries and falls
  back to `{}` when format strings are empty.
- `hyprland/submap` and `hyprland/language` process event payloads directly via
  queued updates instead of polling; `hyprland/language` resolves XKB rules
  from system paths, decodes XML entities, and defaults unqualified `{}` to the
  long layout name.
- Bar-wide wheel scrolling uses bubble-phase delivery so modules with
  `on-scroll-up`/`on-scroll-down` actions receive the event before workspace
  cycling, and module scroll callbacks report whether they handled the event.
- Startup errors such as a malformed config now exit with status 1; closing a
  UI document clears tooltip/menu timers and file-descriptor sources reliably.
- Vertical bars with margins place tooltips and popup menus beside the bar
  instead of overlapping it, clamping them within the output.

### Changed
- Project scope is now X11 **and** Wayland; docs, man pages, package metadata
  and crate descriptions updated accordingly.

## [0.2.0] - 2026-12-19

### Added
- Slider CSS parity: GTK-style `scale > trough > highlight/slider` subnodes are
  matched by the cascade and painted from theme colors, radii, borders, shadows,
  opacity, and min sizes.
- CSS `background-image: url(...)` support with `background-size`,
  `background-position`, `background-repeat`, and shorthand layers. Relative
  URLs resolve against the stylesheet directory; PNG/SVG backgrounds render
  through the existing image cache.
- Physical CSS length units (`cm`, `mm`, `in`, `q`, `pc`, `ch`, `ex`).
- X11 workspace `active-only` option (maps to the current-workspace filter).
- Panic-isolated module callbacks: a failing module logs an error instead of
  aborting the whole bar; release builds now unwind safely.
- Professional packaging: workspace metadata, MSRV 1.89, systemd user service,
  desktop entry, attribution notice, AUR metadata, and updated CI.

### Fixed
- JSONC parser now handles `\xNN` escapes only on unescaped backslashes inside
  strings, preserves literal `\\xNN` text, and rejects invalid hex sequences.
- X11 dock geometry now centers explicit `width`/`height` bars and computes
  root-relative `_NET_WM_STRUT_PARTIAL` ranges for bars on offset outputs.
- Module click handling now stops propagation once a child/module handles the
  press; built-in taskbar actions no longer spawn `/bin/sh`, while user
  `on-click*` commands remain shell-executed; window-count empty/fullscreen
  classes are applied to the module root.
- SNI tray now provides `org.kde.StatusNotifierWatcher` when none exists
  (matching upstream replacement/queue takeover semantics), registers itself
  as a host with local or external watchers, keeps `IconPixmap`/attention
  pixmaps as fallbacks alongside theme names, searches `IconThemePath`, sends
  screen coordinates for item activation/context menus, and renders nested
  DBusMenu submenus with click-to-expand behavior; tooltips refresh when the
  underlying content changes after scrolling.
- Clock module: default calendar `mode-mon-col` is 1, `{ordinal}` emits only
  the ordinal day (`1st`), `exec` actions run asynchronously via `fork_exec`
  with validation, and scroll actions are dispatched.
- Backlight, pulseaudio, wireplumber, sndio, custom and custom-graph modules
  handle configured scroll actions through the shared action resolver;
  backlight enables wheel events by default.
- `systemd-failed-units` reads `SystemState`/`NFailedUnits` through
  `Properties.Get`, parses `ListUnits` rows, honors `hide-on-ok`/formats,
  escapes unit names in tooltips, and applies `ok`/`degraded` classes.
- Bluetooth module applies rfkill state (`disabled`), filters devices to the
  selected adapter, preserves `format-alt`, uses connection/battery format
  keys and battery icons correctly, and handles `rfkill` recharge events.
- WWAN module parses ModemManager `GetManagedObjects` models, state/mode/
  power/operator/SIM properties, `path`/`imei` filters, `hide-disconnected`,
  `format-<state>` and tooltip formats with corrected state enum mapping.
- GPS module defaults to `{mode}`, reports all upstream TPV arguments (with
  legacy aliases), applies fix/disconnected CSS classes and tooltip-format
  states, and honors `hide-disconnected`/`hide-no-fix`.
- Group child packing order mirrors GTK `pack_start` + reversed `pack_end`
  placement for dynamic show/hide and drawer children; initially expanded
  drawers (`reveal-by-default` with `click-to-reveal`, or `start-expanded`)
  also receive the `expanded` class so the first click collapses them.
- Inhibitor decodes the logind D-Bus `h` handle correctly and reconnects when
  the system bus closes; image module honors `tooltip: false`; keyboard-state
  label ordering matches GtkBox end-packing; wireplumber uses separate source
  node names/form factors for Bluetooth detection.
- Custom and custom-graph modules now stream endless `exec` scripts
  line-by-line through a process-group-managed `LineStream` (including restart
  intervals and clean child termination). The custom module wakes event-driven
  workers on scroll and places script classes plus `flat`/`text-button`/
  `image-button` like upstream on the label when no image is configured;
  custom-graph honors RT signals, `exec-on-event`, and adds `flat`/`module`
  classes after replacing script classes.
- JACK module loads `libjack` at runtime (keeping startup independent of JACK
  availability), tracks DSP load/buffer size/sample rate/latency/xruns with
  updatable formats, CSS classes and tooltip defaults, and runs blocking JACK
  calls off the main loop.
- Nested GtkBuilder XML `menu-file` parsing now preserves submenu hierarchies,
  separators, check/radio state, insensitive items, labels with entities and
  `menu-actions` bindings.
- Module parity: network `signalStrength`/`signaldBm` use the clamped
  NetworkManager dBm→percent scale, `frequency` is reported in GHz, state and
  threshold formats honor `format-alt`/`tooltip-format`, the default format is
  `{ifname}`, and clicking no longer synthesizes an `ip link set down` action.
- Pulseaudio volume-state classes/formats (`states`, `format-low`,
  `format-bluetooth-muted` fallback to `format-muted`), the upstream icon alt
  lookup order, markup escaping for sink/source descriptions, and empty-label
  visibility.
- Power-profiles-daemon switches profiles via `Properties.Set`, cycles on
  click with wraparound, parses `ActiveProfile`/`Profiles`/driver fields from
  the daemon, uses the upstream default tooltip, and hides while disconnected.
- MPD `{elapsedTime}`/`{totalTime}` support duration specs such as `%M:%S`
  (including bare `Ns` formatting), matching upstream `std::chrono::seconds`.
- `idle_inhibitor` uses the upstream widget name `idle_inhibitor` so
  `#idle_inhibitor` CSS rules match; `rewrite_string` accepts the common
  empty-value lookahead rule `^(?!.*\S).*`; modules with any `on-scroll-*`
  handler always receive scroll events.
- `format-alt-click` preprocessing is applied to the config shared with the
  module factory (and is idempotent), so clicking `format-alt` modules actually
  toggles their alternate format in running bars.
- Pulseaudio scroll actions now override volume changes (instead of changing
  volume and running the command), horizontal scroll directions work, and an
  unconfigured click no longer toggles mute before `on-click*` commands; sndio
  honors its `on-scroll-*`/`on-click` overrides and default `scroll-step: 5`.
- `f32` format arguments render using shortest decimal notation (no binary
  float artifacts such as `3.140000104904175`).
- Settings portal appearance reads and GeoClue `InUse` queries send the D-Bus
  `(ss)` parameter tuple expected by the services instead of `(vv)`, removing
  startup portal errors and restoring light/dark appearance detection.
- CSS-wide keywords: `font-size: initial` and other typography keywords are no
  longer swallowed as no-ops; `inherit`/`initial`/`unset`/`revert` and
  `all: inherit|initial|unset` reset/inherit properties correctly.
- Slider subnodes: `highlight`/`slider` fall back to the default currentColor
  paint when a matching rule declares no paint, honor highlight
  width/height/min-size geometry, keep the default knob for empty rules,
  ignore zero min sizes as size requests, and center knobs outside troughs.
- Fixed-center sections preserve their own margins and parent padding.
- Pango `font` markup attributes keep digits inside family names
  (`Font Awesome 5 Free 14`), parsing only trailing size/style keywords.
- Border radius supports independent horizontal/vertical radii (`a / b`),
  per-corner two-value syntax, CSS percentage resolution against width/height,
  and elliptical corner paths/borders/shadows.
- Background URLs implement CSS `background-size` (`auto`, lengths, percentages,
  `cover`, `contain`, intrinsic dimensions), `background-position`,
  bidirectional tiling with wrap, and rounded-box clipping.
- Gradients honor `background-size`/`background-position`, per-layer
  `padding-box`/`border-box` clip metadata and `background-clip`; radial
  gradient closest/farthest corner sizing uses true corner distances and
  ellipse aspect ratios.
- Panic on GNU strftime specifiers such as `%Ez` in clock formats; date
  formatting is now panic-free and maps `%Ez` to `+HH:MM` (`%:z`), renders
  unknown specifiers literally, and accepts POSIX `E`/`O` modifiers.
- Bar invisibility/startup blocking on taskbar configs by indexing icon themes
  from `index.theme` `Directories=` and caching `.desktop` lookups.
- Fixed-center absolute boxes overflowed the root border and ratcheted bar
  height every 150 ms; centered boxes are clamped to the root content box and
  natural sizes are re-measured.
- Stale/blank initial frames after KWin asynchronous reparent/redirect:
  repaint on `MapNotify`/`ReparentNotify` plus staggered post-map redraws.
- MPRIS metadata arrays (`xesam:artist`, `xesam:albumArtist`), playerctl short
  player names for CSS/`{player}`/`player-icons`, status-specific formats and
  tooltips, default format/tooltip, explicit zero length limits, and stopped
  player state handling.
- CSS preprocessing/cascade: comment stripping is quote-aware, commented-out
  or multibyte/`@-webkit-keyframes` blocks are handled correctly, `:empty`
  accounts for label text and images, `rem` resolves against the root font
  size, `currentColor` resolves after the full cascade (including background
  and border-color shorthands), and `background` shorthands reset omitted
  size/position/repeat/clip subproperties.
- Gradients and animations: repeating linear/radial gradients paint with a
  repeating spread, unitless zero stops and vertical-first radial `at`
  positions parse correctly, transition/animation longhands preserve values
  set earlier in the same rule, keyframe animations only overwrite properties
  they actually define, and `alternate-reverse` fill endpoints are correct.
- Pango markup composes nested relative sizes (`<big>`, `<small>`, `<sup>`,
  `<sub>`) against the enclosing span size, and malformed/stray ampersands no
  longer prevent later valid entities from decoding.
- Multi-bar UI documents are scoped per module callback/update instead of a
  last-created-window global, the active-document slot is weak, cross-document
  widget operations are rejected, DOM append rejects self/ancestor cycles, and
  direct child mutations refresh `:first-child`/`:last-child`/`:only-child`.
- Widget state flags are kept separate from pointer hover (fixing
  click-to-reveal group toggles after hovering), image setters clear symbolic
  recoloring when switching to full-color pixmaps and preserve pixel size
  when clearing, tooltip markup/plain/custom setters replace each other and
  dismiss visible popups when disabled, and live custom-tooltip content
  updates re-snapshot into the visible popup.
- Popup menus/tooltips clamp to the bar output's monitor rectangle instead of
  the whole X root screen (fixing stacked/offset monitors), the X11 surface
  event source stops and detaches the surface on HUP/ERR, and dynamic module
  children (tray/workspaces/taskbar/upower/image/privacy) are destroyed with
  DOM nodes and per-node maps pruned.
- Layout/rendering: `hexpand`/`vexpand` only expand along the parent box's
  main axis, sliders receive their default/requested geometry even with a
  trough child, URL backgrounds honor `background-clip` (default border-box),
  `url("data:...")` backgrounds decode base64/percent payloads, SVGZ/text/
  embedded-raster icons are enabled with system fonts loaded lazily only for
  SVGs containing text, the image cache is bounded, and icon themes include
  `ScaledDirectories=`.
- X11 workspaces/taskbar/window/language parity: window-rewrite supports
  `{name}`, persistent workspaces keep the `persistent` class, negative-index
  workspaces use `format-for-negative-index`, workspace scrolling uses shared
  direction/reversal/threshold logic, the window module resolves application
  icons and applies `empty`/`solo`/`tiled`/app-id classes to the bar root, and
  language tooltip defaults match sway/hyprland behavior.
- Idle inhibitor now arms its timeout on activation and supports
  dynamic-timeout wheel scrolling; sndio reports normalized percentages with
  `{raw_value}`, restores previous volume on unmute and writes fractional
  `sndioctl` values; MPD uses upstream defaults/tags/click behavior, supports
  Unix sockets and `MPD_HOST`/`MPD_PORT`, and performs all protocol I/O in its
  worker thread with 2 s connect cap; network uses its 60 s default interval,
  correct `linked`/wifi/ethernet state, `ipv4_6`/`ipv6` address selection,
  rfkill boolean config with sysfs initial state, wildcard interfaces, skip
  `iw` on wired links and empty `signalStrengthApp` without a Wi-Fi signal;
  MPRIS maps left/middle/right/8/9 buttons to PlayPause/Previous/Next and
  subscribes to player/property signals; pulseaudio displays the sink
  regardless of `target` (target only controls scroll/mute actions);
  power-profiles-daemon defaults/classes and battery design-capacity fallback
  match upstream; UPower/power-profiles D-Bus calls have bounded timeouts.
- Repeated unknown `@define-color` warnings are now emitted once per name.

## [0.1.0] - 2026-12-08

- Initial Rust/X11 port with the in-tree `waybar-engine` (DOM, GTK CSS subset,
  taffy layout, tiny-skia/cosmic-text renderer, native X11 SHM surface).
- Core utility/base classes, CLI/config/include handling, X11 dock/EWMH
  backend, modules, SNI tray/taskbar, workspaces/window aliases, tooltips,
  popup menus, and upstream-derived test suite.

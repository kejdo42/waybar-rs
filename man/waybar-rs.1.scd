waybar-rs(1)

# NAME

waybar-rs - Waybar-compatible status bar for X11 and Wayland

# SYNOPSIS

*waybar-rs* [*-c* _path_] [*-s* _path_] [*-l* _level_] [*-b* _id_] [*-v*]

# DESCRIPTION

*waybar-rs* is an independent, unofficial Rust port of Waybar for X11 and
Wayland. It reads Waybar-compatible JSONC configuration and GTK CSS
stylesheets and renders the bar with an in-tree CPU renderer (DOM, CSS cascade,
Taffy layout, tiny-skia rasterization, cosmic-text shaping), using either a
native X11 MIT-SHM surface or a Wayland *zwlr_layer_shell_v1* surface with
*wl_shm* buffers. GTK, GDK and GPU rendering are not used.

The binary is installed as *waybar-rs* and a *waybar* compatibility symlink is
provided for existing launch scripts. The process name is always reported as
*waybar-rs*.

# OPTIONS

*-c* _path_, *--config* _path_
	Use the given JSONC configuration file instead of searching the standard
	configuration directories.

*-s* _path_, *--style* _path_
	Use the given CSS stylesheet instead of searching the standard style
	directories.

*-l* _level_, *--log-level* _level_
	Set the log level to *trace*, *debug*, *info*, *warning*, *error*,
	*critical* or *off*. The default is *info*.

*-b* _id_, *--bar* _id_
	Select the multi-bar configuration entry whose *id* matches _id_.

*-v*, *--version*
	Print the version and exit.

*-h*, *--help*
	Print command-line help and exit.

# FILES

Configuration search order (first existing file wins):

- *$XDG_CONFIG_HOME/waybar/* (*config* or *config.jsonc*)
- *~/.config/waybar/*
- *~/waybar/*
- */etc/xdg/waybar/*

The stylesheet search order is the same for *style.css*, *style-light.css* and
*style-dark.css*. A package installation ships defaults in
*/etc/xdg/waybar/* and helper scripts in */usr/share/waybar/custom_modules/*.

A systemd user unit is installed as *waybar-rs.service* (with a *waybar.service*
alias); enable it with `systemctl --user enable --now waybar-rs.service`. An
autostart desktop entry is available at
*/usr/share/applications/waybar-rs.desktop* for copying to
*~/.config/autostart/*.

# ENVIRONMENT

*DISPLAY*
	X11 display to connect to when no Wayland compositor is available.

*WAYLAND_DISPLAY*
	Wayland compositor socket to connect to. A compositor supporting
	*zwlr_layer_shell_v1* is required (for example Hyprland, Sway or River).
	When both variables are set, native Wayland is preferred.

*XDG_CONFIG_HOME*
	Overrides *~/.config* for configuration lookup.

*JOURNAL_STREAM*
	When set by systemd to point at this process's stderr, logs are sent to the
	journald native socket instead of the console.

*WAYBAR_OUTPUT_NAME*
	Set for commands spawned by modules to the monitor output name.

# SIGNALS

*SIGUSR1*
	Toggle bar visibility by default (configurable with *on-sigusr1* in
	*waybar*(5)).

*SIGUSR2*
	Reload configuration and stylesheet in place by default (configurable with
	*on-sigusr2*).

*SIGINT*
	Exit cleanly.

# COMPATIBILITY

Waybar configuration keys, module names, CSS selectors and filesystem lookup
follow upstream Waybar. On Wayland, bars use layer-shell panels and Hyprland
modules use Hyprland IPC natively (including Lua dispatch); other Wayland-only
compositor modules are mapped to equivalents where possible or disabled with a
warning, and bar options such as *blur* have no effect. Known deviations are
documented in the repository's *README.md* and *CHANGELOG.md*.

# SEE ALSO

*waybar*(5), *waybar-styles*(5), *waybar-clock*(5), *waybar-network*(5)

The upstream Waybar project is at https://github.com/Alexays/Waybar.

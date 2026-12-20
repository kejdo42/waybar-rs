# Contributing to waybar-rs

Thanks for helping improve waybar-rs. This project is an unofficial Rust port of Waybar for X11 and Wayland with an
in-tree software rendering engine.

## Build and test

The repository is a Cargo workspace (`waybar-rs` + `waybar-engine`).

Requirements (Arch Linux):

```bash
sudo pacman -S --needed base-devel rust clang pkgconf glib2 libpulse libpipewire systemd-libs scdoc
```

MSRV: **Rust 1.89** (required by locked dependencies). CI verifies formatting,
clippy, tests, the MSRV build, and a locked release build.

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

Visual/live checks need an X11 display (use an isolated display if possible) or a Wayland compositor with `zwlr_layer_shell_v1`:

```bash
target/release/waybar-rs -c path/to/config -s path/to/style.css -l info
```

## Guidelines

- Keep changes focused and add regression tests for bug fixes (engine unit
  tests for CSS/layout/render behavior; config/util parity tests in `tests/`).
- Never execute untrusted Waybar configs directly. Config test fixtures must
  sanitize `exec`, `on-click*`, `on-scroll*`, `menu-file`, and `include` paths.
- Preserve upstream Waybar semantics unless an X11/Wayland backend deviation is
  intentional; document deviations in `README.md` and `CHANGELOG.md`.
- `unsafe` blocks require a `// SAFETY:` comment; the lint configuration
  enforces this and denies undocumented unsafe blocks.
- Keep `Cargo.lock` updated (`cargo check --locked` must pass).
- Update `CHANGELOG.md` for user-visible changes and packaging updates.

## Packaging

AUR files live in `packaging/aur/` (`PKGBUILD` and generated `.SRCINFO`).
The PKGBUILD fetches the pinned `v$pkgver` git tag, so push the repository and
annotated tag before submitting/updating the AUR package. Test it in a clean
directory with `makepkg --cleanbuild` (or a local `git+file://...#tag=v$pkgver`
substitute before the remote exists), then validate with `namcap`,
`desktop-file-validate`, `systemd-analyze verify --man=no`, and an extracted
package smoke test.

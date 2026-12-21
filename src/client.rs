// client.cpp / client.hpp — X11 client, outputs, CSS, reload, CLI.
//
// GTK4's GtkApplication/GDK display were replaced by a plain GLib main loop,
// an x11rb connection for output enumeration/RandR hotplug events, and
// per-bar engine documents that receive the parsed stylesheet directly.

use std::cell::RefCell;
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::Value;

use crate::bar::{Bar, WaybarOutput};
use crate::config::{find_config_path, Config};
use crate::util::css_reload_helper::CssReloadHelper;
use crate::util::portal::{Appearance, Portal};
use crate::util::transform_8bit_to_rgba::transform_8bit_to_hex;

pub struct Client {
    pub main_loop: Option<glib::MainLoop>,
    pub bars: Vec<Bar>,
    pub config: Config,
    pub bar_id: String,

    css_source: String,
    css_base_dir: PathBuf,
    m_css_reload_helper: Option<Rc<RefCell<CssReloadHelper>>>,
    m_css_file: String,
    portal: Option<Portal>,
    monitor_source: Option<glib::SourceId>,
    pub reload: bool,
}

impl Client {
    pub fn new() -> Self {
        Self {
            main_loop: None,
            bars: Vec::new(),
            config: Config::new(),
            bar_id: String::new(),
            css_source: String::new(),
            css_base_dir: PathBuf::from("."),
            m_css_reload_helper: None,
            m_css_file: String::new(),
            portal: None,
            monitor_source: None,
            reload: false,
        }
    }

    /// `inst`. Process-global singleton.
    pub fn inst() -> Rc<RefCell<Client>> {
        thread_local! {
            static INSTANCE: RefCell<Option<Rc<RefCell<Client>>>> = const { RefCell::new(None) };
        }
        INSTANCE.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = Some(Rc::new(RefCell::new(Client::new())));
            }
            match slot.as_ref() {
                Some(instance) => Rc::clone(instance),
                None => unreachable!("instance just created"),
            }
        })
    }

    /// `Client::reset`: stop the GLib main loop. Bars are torn down after
    /// `run()` returns, never from inside an event callback.
    pub fn reset(&mut self) {
        if let Some(main_loop) = &self.main_loop {
            main_loop.quit();
        }
    }

    /// `getStyle`. CLI `style`, else `style-light/style-dark` + `style.css`,
    /// per portal appearance. Falls back across `CONFIG_DIRS`.
    fn get_style(&self, style: &str, appearance: Option<Appearance>) -> String {
        if !style.is_empty() {
            return style.to_string();
        }

        let prefer_light = matches!(appearance, Some(Appearance::Light));
        let prefer_dark = matches!(appearance, Some(Appearance::Dark));
        let first = if prefer_light {
            "style-light.css"
        } else if prefer_dark {
            "style-dark.css"
        } else {
            "style.css"
        };

        // `style-light.css`, `style-dark.css`, `style.css`, first match.
        if prefer_light || prefer_dark {
            let mut dirs = crate::config::config_dirs();
            if let Ok(env) = std::env::var(crate::config::CONFIG_PATH_ENV) {
                dirs.insert(0, env);
            }
            if let Some(found) = find_config_path(&[first], &dirs) {
                return found;
            }
        }

        let mut dirs = crate::config::config_dirs();
        if let Ok(env) = std::env::var(crate::config::CONFIG_PATH_ENV) {
            dirs.insert(0, env);
        }
        find_config_path(&["style.css"], &dirs).unwrap_or_else(|| "style.css".to_string())
    }

    /// `setupCss`. Parses the stylesheet once and installs it on every open
    /// bar document; newly created bars receive the cached source.
    pub fn setup_css(&mut self, css_file: &str) {
        let (css, base_dir) = load_css_file(css_file);
        self.css_source = css.clone();
        self.css_base_dir = base_dir.clone();
        for bar in &mut self.bars {
            let doc = bar.window.doc();
            doc.set_stylesheet(&css, &base_dir);
            doc.mark_dirty();
            bar.refit_natural_size();
        }
    }

    /// `getOutputConfigs`.
    fn get_output_configs(&self, output: &WaybarOutput) -> Vec<Value> {
        self.config.get_output_configs(
            &output.name,
            &output.identifier,
            output.width,
            output.height,
        )
    }

    /// `createBarsBatch`, single output, retained for API parity.
    fn create_bars_for_output(&mut self, output: &WaybarOutput) {
        let matching = self.get_output_configs(output);
        for mut per in matching {
            // Normalize `format-alt-click` once on the shared config so both
            // the Bar and its Factory observe the button number.
            for key in ["modules-left", "modules-center", "modules-right"] {
                crate::bar::setup_alt_format_list(&mut per, key);
            }
            let mut bar = Bar::new(output.clone(), per.clone());
            {
                let doc = bar.window.doc();
                doc.set_stylesheet(&self.css_source, &self.css_base_dir);
                // Park the persistent menu/tooltip windows off-screen once so
                // the first open is a move rather than a WM-animated map.
                doc.prepare_popup_surfaces();
            }

            // `setupWidgets`: construct modules through `Factory`, then pack.
            {
                let doc = bar.window.doc();
                crate::ui::with_current(doc, || {
                    let mut factory = crate::factory::Factory::new(&bar, &per);
                    bar.load_modules(&mut factory);
                });
            }

            // Present maps the dock and resumes modules. Run one layout/render
            // pass so allocated dimensions are available to the global-offset
            // calculation, then re-apply hints. KWin drops a single
            // `ConfigureWindow` issued too early, hence the deferred repeats.
            let doc = bar.window.doc();
            // Cascade styles and measure the styled bar height before mapping,
            // so configs without an explicit `height` (and CSS window margins)
            // get a surface tall enough for their content.
            doc.render_now();
            let (surface_width, surface_height) = doc.surface_size();
            if bar.position.is_vertical() {
                let natural_width = doc.natural_width_for_height(surface_height.max(1));
                bar.fit_natural_width(natural_width);
            } else {
                let natural_height = doc.natural_height_for_width(surface_width.max(1));
                bar.fit_natural_height(natural_height);
            }
            doc.render_now();
            let hints = bar.x11_hints();
            bar.present();
            let width = bar.window.width();
            let height = bar.window.height();
            bar.configure_global_offset(width, height);
            hints.apply(&bar.window);
            let map_hints = hints.clone();
            let map_window = bar.window.clone();
            glib::idle_add_local_once(move || map_hints.apply(&map_window));
            let late_hints = bar.x11_hints();
            let late_window = bar.window.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
                late_hints.apply(&late_window);
            });

            self.bars.push(bar);
        }
    }

    /// `handleMonitorAdded`. Create bars for an already-enumerated output.
    fn handle_monitor_added(&mut self, output: WaybarOutput) {
        self.create_bars_for_output(&output);
    }

    /// `sync_outputs`. Rescan; remove outputs that vanished; add new ones.
    fn sync_outputs(&mut self) {
        let outputs = Client::outputs_from_display();
        let live_names: Vec<String> = outputs.iter().map(|o| o.name.clone()).collect();

        let mut removed: Vec<String> = Vec::new();
        for bar in &self.bars {
            let name = &bar.output.name;
            if !live_names.contains(name) && !removed.contains(name) {
                removed.push(name.clone());
            }
        }
        for name in removed {
            self.handle_monitor_removed(&name);
        }

        let mut to_add = Vec::new();
        let mut updated = Vec::new();
        for output in outputs {
            if let Some(index) = self.bars.iter().position(|b| b.output.name == output.name) {
                let current = &self.bars[index].output;
                if current.width != output.width
                    || current.height != output.height
                    || current.x != output.x
                    || current.y != output.y
                    || current.root_width != output.root_width
                    || current.root_height != output.root_height
                {
                    updated.push((index, output));
                }
            } else {
                to_add.push(output);
            }
        }
        for (index, output) in updated {
            if let Some(bar) = self.bars.get_mut(index) {
                bar.update_output(output);
            }
        }
        for output in to_add {
            self.handle_monitor_added(output);
        }
    }

    /// `handleMonitorRemoved`.
    fn handle_monitor_removed(&mut self, name: &str) {
        let mut removed = Vec::new();
        let mut retained = Vec::new();
        for bar in std::mem::take(&mut self.bars) {
            if bar.output.name == name || bar.output.identifier == name {
                removed.push(bar);
            } else {
                retained.push(bar);
            }
        }
        self.bars = retained;
        for mut bar in removed {
            bar.close();
        }
    }

    pub fn outputs_from_display() -> Vec<WaybarOutput> {
        if waybar_engine::surface::wayland::available() {
            if let Ok(outputs) = waybar_engine::surface::wayland::enumerate_outputs() {
                if !outputs.is_empty() {
                    let root_width = outputs
                        .iter()
                        .map(|output| output.x + output.width)
                        .max()
                        .unwrap_or(1920)
                        .max(1);
                    let root_height = outputs
                        .iter()
                        .map(|output| output.y + output.height)
                        .max()
                        .unwrap_or(1080)
                        .max(1);
                    return outputs
                        .into_iter()
                        .map(|output| WaybarOutput {
                            name: output.name,
                            identifier: output.identifier,
                            width: output.width,
                            height: output.height,
                            x: output.x,
                            y: output.y,
                            root_width,
                            root_height,
                        })
                        .collect();
                }
            }
        }

        use x11rb::connection::Connection as _;
        use x11rb::protocol::randr::ConnectionExt as _;
        use x11rb::protocol::xproto::ConnectionExt as _;

        let Ok((conn, screen_num)) = x11rb::connect(None) else {
            return Vec::new();
        };
        let screen = &conn.setup().roots[screen_num];

        if let Ok(cookie) = conn.randr_get_monitors(screen.root, true) {
            if let Ok(reply) = cookie.reply() {
                if !reply.monitors.is_empty() {
                    let mut outputs = Vec::new();
                    for (index, monitor) in reply.monitors.into_iter().enumerate() {
                        let name = if monitor.name != 0 {
                            conn.get_atom_name(monitor.name)
                                .ok()
                                .and_then(|cookie| cookie.reply().ok())
                                .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
                                .unwrap_or_default()
                        } else {
                            String::new()
                        };
                        let name = if name.is_empty() {
                            format!("monitor-{index}")
                        } else {
                            name
                        };
                        outputs.push(WaybarOutput {
                            name,
                            identifier: String::new(),
                            width: i32::from(monitor.width),
                            height: i32::from(monitor.height),
                            x: i32::from(monitor.x),
                            y: i32::from(monitor.y),
                            root_width: i32::from(screen.width_in_pixels),
                            root_height: i32::from(screen.height_in_pixels),
                        });
                    }
                    return outputs;
                }
            }
        }

        // RandR 1.5 monitor list unavailable: fall back to the root screen.
        vec![WaybarOutput {
            name: "screen".to_string(),
            identifier: String::new(),
            width: i32::from(screen.width_in_pixels),
            height: i32::from(screen.height_in_pixels),
            x: 0,
            y: 0,
            root_width: i32::from(screen.width_in_pixels),
            root_height: i32::from(screen.height_in_pixels),
        }]
    }

    fn can_connect_x11() -> bool {
        x11rb::connect(None).is_ok()
    }

    /// Watches output changes through the active display server and rescans
    /// outputs when the monitor layout changes.
    fn watch_monitors(client: &Rc<RefCell<Client>>) -> Option<glib::SourceId> {
        if waybar_engine::surface::wayland::available() {
            let weak = Rc::downgrade(client);
            return Some(glib::timeout_add_local(
                std::time::Duration::from_secs(2),
                move || {
                    if let Some(client) = weak.upgrade() {
                        client.borrow_mut().sync_outputs();
                    }
                    glib::ControlFlow::Continue
                },
            ));
        }

        use x11rb::connection::Connection as _;
        use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};

        let (conn, screen_num) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots[screen_num].root;
        if let Err(error) = conn.randr_select_input(
            root,
            NotifyMask::SCREEN_CHANGE | NotifyMask::CRTC_CHANGE | NotifyMask::OUTPUT_CHANGE,
        ) {
            log::debug!("RandR select_input failed: {error}");
        }
        let _ = conn.flush();
        let fd = conn.stream().as_raw_fd();
        let weak = Rc::downgrade(client);
        let source = glib::source::unix_fd_add_local(
            fd,
            glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
            move |_, _| {
                let mut saw_event = false;
                loop {
                    match conn.poll_for_event() {
                        Ok(Some(_)) => saw_event = true,
                        Ok(None) => break,
                        Err(_) => break,
                    }
                }
                if saw_event {
                    if let Some(client) = weak.upgrade() {
                        client.borrow_mut().sync_outputs();
                    }
                }
                glib::ControlFlow::Continue
            },
        );
        Some(source)
    }

    /// `Client::main`. Engine-backed X11 entry; CLI mirrors upstream
    /// `clara` → `clap`.
    /// Releases transient allocations retained by the allocator after module
    /// startup/icon/desktop-entry lookups (glibc otherwise keeps multi-megabyte
    /// free heap arenas mapped for the lifetime of the process).
    /// Dynamic module text can outgrow the initial empty-label size; check
    /// laid-out bounds a few times per second and grow bar thickness when
    /// needed (vertical bars auto-width, auto-height horizontal bars).
    fn schedule_size_refit(client: &Rc<RefCell<Client>>) {
        let weak = Rc::downgrade(client);
        glib::timeout_add_local(std::time::Duration::from_millis(150), move || {
            let Some(client) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let mut instance = client.borrow_mut();
            for bar in &mut instance.bars {
                bar.refit_if_needed();
            }
            glib::ControlFlow::Continue
        });
    }

    fn schedule_memory_trim() {
        // Initial module updates and icon/desktop-entry lookups allocate and
        // release several megabytes across worker threads; trim a few times
        // while startup settles, then periodically.
        for delay_ms in [1000u64, 2500, 5000, 9000] {
            glib::timeout_add_local_once(std::time::Duration::from_millis(delay_ms), move || {
                trim_allocator();
                if delay_ms >= 5000 {
                    evict_cold_code();
                }
            });
        }
        glib::timeout_add_local(std::time::Duration::from_secs(20), || {
            trim_allocator();
            evict_cold_code();
            glib::ControlFlow::Continue
        });
    }

    pub fn run_app(
        &mut self,
        config_opt: &str,
        style_opt: &str,
        log_level: &str,
        bar_id: &str,
    ) -> i32 {
        let _ = log_level; // env_logger in `main`
        self.bar_id = bar_id.to_string();
        self.reload = false;

        if !waybar_engine::surface::wayland::available() && !Self::can_connect_x11() {
            log::error!("Bar needs to run under X11 or Wayland");
            log::error!("Cannot open display");
            return 1;
        }

        let mut config = Config::new();
        if let Err(e) = config.load(config_opt) {
            log::error!("Error in command line: {e}");
            return 1;
        }

        let reload_style_on_change = match config.config() {
            Value::Array(items) => items.iter().any(|v| {
                v.get("reload_style_on_change")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            }),
            value => value
                .get("reload_style_on_change")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };

        let client = Client::inst();
        let main_loop = glib::MainLoop::new(None, false);
        {
            let mut instance = client.borrow_mut();
            if let Some(source) = instance.monitor_source.take() {
                crate::util::remove_source(source);
            }
            instance.main_loop = Some(main_loop.clone());
            instance.config = config;
            let css_file = instance.get_style(style_opt, None);
            instance.m_css_file = css_file.clone();
            instance.setup_css(&css_file);
        }

        if reload_style_on_change {
            let client_for_reload = Rc::clone(&client);
            let css_file = client.borrow().m_css_file.clone();
            let mut reload = CssReloadHelper::new(css_file, move |_changed| {
                let mut instance = client_for_reload.borrow_mut();
                let root = instance.m_css_file.clone();
                instance.setup_css(&root);
            });
            reload.monitor_changes();
            client.borrow_mut().m_css_reload_helper = Some(Rc::new(RefCell::new(reload)));
        }

        if let Ok(portal) = Portal::new() {
            let sig = portal.signal_appearance_changed();
            let style = style_opt.to_string();
            sig.connect(move |appearance| {
                let client = Client::inst();
                let mut instance = client.borrow_mut();
                let css_file = instance.get_style(&style, Some(appearance));
                if css_file != instance.m_css_file {
                    instance.m_css_file = css_file.clone();
                    instance.setup_css(&css_file);
                }
            });
            client.borrow_mut().portal = Some(portal);
        }

        let outputs = Client::outputs_from_display();
        for output in outputs {
            client.borrow_mut().handle_monitor_added(output);
        }

        let monitor_source = Self::watch_monitors(&client);
        client.borrow_mut().monitor_source = monitor_source;
        Self::schedule_memory_trim();
        Self::schedule_size_refit(&client);

        main_loop.run();

        // Tear down bars after the loop exits, matching upstream's deferred
        // destruction outside GTK callbacks.
        let mut instance = client.borrow_mut();
        instance.monitor_source = None;
        instance.portal = None;
        instance.main_loop = None;
        instance.bars.clear();
        0
    }
}

fn load_css_file(css_file: &str) -> (String, PathBuf) {
    let base_dir = std::fs::canonicalize(css_file)
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    match transform_8bit_to_hex(css_file) {
        Ok(transform) => (transform.css, base_dir),
        Err(_) => {
            log::error!("Can't open style file");
            (String::new(), base_dir)
        }
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

/// `AModule::MODULE_CLASS` re-export.
pub const MODULE_CLASS_REEXPORT: &str = crate::a_module::MODULE_CLASS;

#[allow(dead_code, reason = "holds AModuleBase parity; unused scaffolding")]
fn _unused(_: &AModuleBaseAlias) {}

type AModuleBaseAlias = crate::a_module::AModuleBase;

pub(crate) fn trim_allocator() {
    // SAFETY: `malloc_trim` only releases free pages back to the kernel; it
    // does not touch live allocations and is safe from the main thread.
    let trimmed = unsafe { libc::malloc_trim(0) };
    if std::env::var_os("WAYBAR_DEBUG_MEM").is_some() {
        log::info!("malloc_trim -> {trimmed}");
    }
}

/// Drops resident file-backed code pages that kernel fault-around pulled in
/// during startup but that the steady-state bar does not execute. This is a
/// page-cache reclamation hint only: content stays in the file, so any page
/// needed later faults back transparently. Relocated RELRO/data mappings are
/// never touched.
fn evict_cold_code() {
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
        return;
    };
    let exe = std::fs::read_link("/proc/self/exe").ok();
    let skip_pages = [
        (evict_cold_code as *const () as usize) & !0xfff,
        (libc::madvise as *const () as usize) & !0xfff,
    ];
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let (Some(range), Some(perms), Some(offset), Some(_dev), Some(_inode), Some(path)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let Some((start_hex, end_hex)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (
            usize::from_str_radix(start_hex, 16),
            usize::from_str_radix(end_hex, 16),
        ) else {
            continue;
        };
        let own = exe
            .as_deref()
            .is_some_and(|exe| std::path::Path::new(path) == exe);
        let drop = if own {
            perms.starts_with("r-x") || (perms.starts_with("r--") && offset == "00000000")
        } else {
            path.starts_with('/') && path.contains(".so") && perms.starts_with("r-x")
        };
        if !drop || end <= start {
            continue;
        }
        let mut cursor = start;
        for &skip in &skip_pages {
            if skip >= cursor && skip < end {
                madvise_dontneed(cursor, skip);
                cursor = skip + 4096;
            }
        }
        if cursor < end {
            madvise_dontneed(cursor, end);
        }
    }
    if std::env::var_os("WAYBAR_DEBUG_MEM").is_some() {
        log::info!("evicted cold code pages");
    }
}

fn madvise_dontneed(start: usize, end: usize) {
    if end <= start {
        return;
    }
    // SAFETY: `start` is page-aligned and `[start, end)` lies within a valid
    // read/execute file mapping from `/proc/self/maps`; MADV_DONTNEED simply
    // drops the page-table entries (file content is reloaded on next access)
    // and MADV_RANDOM stops fault-around from re-reading 64 KiB around each
    // cold page.
    let ptr = start as *mut libc::c_void;
    let len = end - start;
    // SAFETY: see above; the same valid mapping is passed to madvise.
    unsafe {
        let _ = libc::madvise(ptr, len, libc::MADV_DONTNEED);
    }
    // SAFETY: see above; MADV_RANDOM changes fault-around behavior only.
    unsafe {
        let _ = libc::madvise(ptr, len, libc::MADV_RANDOM);
    }
}

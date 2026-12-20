// x11/dpms.rs — DPMS state and control via the X11 DPMS extension.
// Replaces the Wayland idle module where only X11 is available.

use x11rb::connection::Connection as _;
use x11rb::protocol::dpms::{self, DPMSMode};

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;
use crate::x11::connection::X11Connection;

pub struct Dpms {
    pub label_base: ALabel,
    #[allow(dead_code, reason = "retained so the periodic worker lives until drop")]
    thread_: SleeperThread,
}

impl Dpms {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "dpms", id, "{status}", 1, false, true, true);
        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            thread_,
        }
    }

    fn is_off() -> bool {
        X11Connection::connect()
            .and_then(|x| {
                dpms::info(&x.conn)
                    .map_err(anyhow::Error::from)
                    .and_then(|cookie| cookie.reply().map_err(anyhow::Error::from))
                    .map(|reply| u16::from(reply.power_level) != u16::from(DPMSMode::ON))
            })
            .unwrap_or(false)
    }

    fn set_on(on: bool) {
        let Ok(x) = X11Connection::connect() else {
            return;
        };
        let level = if on { DPMSMode::ON } else { DPMSMode::OFF };
        if let Ok(cookie) = dpms::force_level(&x.conn, level) {
            let _ = cookie.check();
        }
        let _ = x.conn.flush();
    }

    pub fn update_inner(&mut self) {
        let off = Self::is_off();
        let status = if off { "off" } else { "on" };
        let remove = if off { "on" } else { "off" };
        self.label_base.label.remove_css_class(remove);
        self.label_base.label.add_css_class(status);

        let mut args = ArgStore::new();
        args.add("status", status);
        args.add("icon", self.label_base.get_icon(0, status, 0));
        let rendered = format_args(&self.label_base.format, &args);
        self.label_base.label.set_markup(&rendered);
        self.label_base.base.update();
    }

    pub fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        if event.button == 1 {
            Self::set_on(Self::is_off());
            self.label_base.base.dp.emit();
        }
        self.label_base.handle_toggle(event)
    }
}

impl IModule for Dpms {
    fn base(&self) -> &AModuleBase {
        &self.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.label_base.base
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.label_base.base.event_box.as_ref()
    }

    fn do_action(&mut self, name: &str) {
        match name {
            "on" => Self::set_on(true),
            "off" => Self::set_on(false),
            "toggle" => Self::set_on(Self::is_off()),
            _ => {}
        }
    }

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        Dpms::handle_toggle(self, event)
    }
}

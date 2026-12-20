// user.cpp — login, uptime, avatar.

use chrono::{Duration, Local};
use serde_json::Value;

use crate::a_icon_label::AIconLabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

pub const LEFT_MOUSE_BUTTON_CODE: u32 = 1;
pub const DEFAULT_USER_IMAGE_WIDTH: i32 = 20;
pub const DEFAULT_USER_IMAGE_HEIGHT: i32 = 20;

pub struct User {
    pub icon_label: AIconLabel,
    thread_: SleeperThread,
}

impl User {
    pub fn new(id: &str, config: &Value) -> Self {
        let icon_label = AIconLabel::new(
            config,
            "user",
            id,
            "{user} {work_H}:{work_M}",
            60,
            false,
            true,
            true,
        );
        icon_label.box_.set_spacing(0);
        let mut result = Self {
            icon_label,
            thread_: SleeperThread::new(),
        };

        if result.icon_label.icon_enabled() {
            result.init_avatar(config);
        }
        result.init_update_worker();
        result
    }

    pub fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        let config = &self.icon_label.label_base.base.config;
        let open_on_click = config
            .get("open-on-click")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if open_on_click && e.button == LEFT_MOUSE_BUTTON_CODE {
            let mut open_path = self.get_user_home_dir();
            if let Some(custom_path) = config.get("open-path").and_then(|v| v.as_str()) {
                if !custom_path.is_empty() {
                    open_path = custom_path.to_string();
                }
            }
            let uri = format!("file:///{open_path}");
            let _ = gio::AppInfo::launch_default_for_uri(&uri, None::<&gio::AppLaunchContext>);
            return true;
        }
        false
    }

    pub fn uptime_as_seconds(&self) -> i64 {
        let mut uptime: i64 = 0;
        // SAFETY: `sysinfo` POD; libc call.
        let mut s_info: libc::sysinfo = unsafe { std::mem::zeroed() };
        // SAFETY: `s_info` points at valid memory.
        if unsafe { libc::sysinfo(&mut s_info) } == 0 {
            uptime = s_info.uptime;
        }
        uptime
    }

    pub fn get_user_login(&self) -> String {
        std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_default()
    }

    pub fn get_user_home_dir(&self) -> String {
        dirs::home_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    }

    fn init_update_worker(&mut self) {
        let dp = self.icon_label.label_base.base.dp.clone();
        let interval = self
            .icon_label
            .label_base
            .interval
            .max(std::time::Duration::from_millis(1));
        let handle = self.thread_.handle();
        let mut thread = std::mem::take(&mut self.thread_);
        thread.set(move || {
            dp.emit();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let diff = (now.as_millis() as u64) % interval.as_millis().max(1) as u64;
            handle.sleep_for(interval - std::time::Duration::from_millis(diff));
        });
        self.thread_ = thread;
    }

    fn init_avatar(&mut self, config: &Value) {
        let height = config
            .get("height")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_USER_IMAGE_HEIGHT as u64) as i32;
        let width = config
            .get("width")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_USER_IMAGE_WIDTH as u64) as i32;

        if let Some(user_avatar) = config.get("avatar").and_then(|v| v.as_str()) {
            if !user_avatar.is_empty() {
                self.init_user_avatar(user_avatar, width, height);
                return;
            }
        }
        self.init_default_user_avatar(width, width); // upstream passes width,width
    }

    pub fn get_default_user_avatar_path(&self) -> String {
        format!("{}/.face", self.get_user_home_dir())
    }

    fn init_default_user_avatar(&mut self, width: i32, height: i32) {
        let path = self.get_default_user_avatar_path();
        self.init_user_avatar(&path, width, height);
    }

    fn init_user_avatar(&mut self, path: &str, _width: i32, _height: i32) {
        if std::path::Path::new(path).exists() {
            self.icon_label
                .image
                .set_from_file(Some(std::path::Path::new(path)));
            self.icon_label.image.set_pixel_size(_width.min(_height));
        } else {
            remove_from_parent(self.icon_label.image.clone().0);
        }
    }

    pub fn update_inner(&mut self) {
        let mut system_user = self.get_user_login();
        system_user.make_ascii_uppercase();

        let uptime_seconds = self.uptime_as_seconds();
        let current_system_time = Local::now();
        let start_system_time = current_system_time - Duration::seconds(uptime_seconds);
        let work_system_days = uptime_seconds / 86400;

        // `workSystemTimeSeconds` duration since boot rendered `H:M:S`.
        let remainder = uptime_seconds % 86400;
        let work_h = remainder / 3600;
        let work_m = (remainder % 3600) / 60;
        let work_s = remainder % 60;

        let mut args = ArgStore::new();
        args.add("up_H", start_system_time.format("%H").to_string());
        args.add("up_M", start_system_time.format("%M").to_string());
        args.add("up_d", start_system_time.format("%d").to_string());
        args.add("up_m", start_system_time.format("%m").to_string());
        args.add("up_Y", start_system_time.format("%Y").to_string());
        args.add("work_d", work_system_days);
        args.add("work_H", format!("{work_h:02}"));
        args.add("work_M", format!("{work_m:02}"));
        args.add("work_S", format!("{work_s:02}"));
        args.add("user", system_user);

        let format = self.icon_label.label_base.format.clone();
        let rendered = format_args(&format, &args);
        self.icon_label.label_base.set_label_markup(&rendered);
        self.icon_label.update_inner();
    }
}

fn remove_from_parent(widget: crate::ui::Widget) {
    crate::ui::remove_from_parent(&widget);
}

impl IModule for User {
    fn base(&self) -> &AModuleBase {
        &self.icon_label.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.icon_label.label_base.base
    }
    fn update(&mut self) {
        self.update_inner();
    }
    fn widget(&self) -> &crate::ui::Widget {
        self.icon_label.widget()
    }
    fn do_action(&mut self, _name: &str) {}
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        User::handle_toggle(self, e)
    }
}

// `SleeperThread` default retained.
#[allow(dead_code, reason = "type alias parity")]
type _Sleeper = SleeperThread;

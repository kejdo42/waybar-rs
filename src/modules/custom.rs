// custom.cpp — `custom/<name>`, raw + JSON output, workers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::a_icon_label::AIconLabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent, MODULE_CLASS};
use crate::util::coalescing_dispatcher::CoalescingDispatcher;
use crate::util::command::{self, Res};
use crate::util::command_line_stream::LineStream;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::json::JsonParser;
use crate::util::sleeper_thread::SleeperThread;

pub struct Custom {
    pub icon_label: AIconLabel,
    pub name_: String,
    pub output_name_: String,
    pub id_: String,
    pub text_: String,
    pub alt_: String,
    pub tooltip_: String,
    pub class_: Vec<String>,
    applied_classes_: Vec<String>,
    pub percentage_: i32,
    pub image_path_: String,
    pub image_name_: String,
    pub app_icon_size_: u32,
    pub tooltip_format_enabled_: bool,
    module_widget_: crate::ui::Widget,
    output_: Arc<Mutex<Res>>,
    thread_: SleeperThread,
    continuous_stream_: Option<Arc<Mutex<LineStream>>>,
    continuous_thread_: Option<std::thread::JoinHandle<()>>,
    continuous_active_: Arc<AtomicBool>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn sanitize(s: &str) -> String {
    s.to_string()
}

pub(crate) fn escape_markup(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

impl Custom {
    pub fn new(name: &str, id: &str, config: &serde_json::Value, output_name: &str) -> Self {
        let icon_label = AIconLabel::new(
            config,
            &format!("custom-{name}"),
            id,
            "{}",
            0,
            false,
            false,
            false,
        );

        let embedded_icon_enabled_ = !config
            .get("escape")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if config.is_null() {
            log::warn!("There is no configuration for 'custom/{name}', element will be hidden");
        }

        let image_path_ = config
            .get("image-path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let image_name_ = config
            .get("image-name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let app_icon_size_ = config
            .get("icon-size")
            .and_then(|v| v.as_u64())
            .unwrap_or(24) as u32;

        // Without a configured image the module renders as a plain ALabel:
        // the label carries the #custom-<name> widget name, the id and
        // MODULE_CLASS so selectors such as `label.module` keep matching.
        let image_present_ = !image_path_.is_empty()
            || !image_name_.is_empty()
            || config
                .get("icon")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        let module_widget_is_label_ = !image_present_;
        if module_widget_is_label_ {
            icon_label.box_.set_widget_name("");
            icon_label.box_.remove_css_class(MODULE_CLASS);
            if !id.is_empty() {
                icon_label.box_.remove_css_class(id);
            }
            let label_widget = icon_label.label_base.label.widget().clone();
            label_widget.set_widget_name(&format!("custom-{name}"));
            label_widget.add_css_class(MODULE_CLASS);
            if !id.is_empty() {
                label_widget.add_css_class(id);
            }
        }
        let module_widget_ = if module_widget_is_label_ {
            crate::ui::Widget::from(icon_label.label_base.label.widget().clone())
        } else {
            crate::ui::Widget::from(icon_label.box_.clone())
        };

        let mut result = Self {
            icon_label,
            name_: name.to_string(),
            output_name_: output_name.to_string(),
            id_: id.to_string(),
            text_: String::new(),
            alt_: String::new(),
            tooltip_: String::new(),
            class_: Vec::new(),
            applied_classes_: Vec::new(),
            percentage_: 0,
            image_path_,
            image_name_,
            app_icon_size_,
            tooltip_format_enabled_: config
                .get("tooltip-format")
                .map(|v| v.is_string())
                .unwrap_or(false),
            module_widget_,
            output_: Arc::new(Mutex::new(Res {
                exit_code: 0,
                out: String::new(),
            })),
            thread_: SleeperThread::new(),
            continuous_stream_: None,
            continuous_thread_: None,
            continuous_active_: Arc::new(AtomicBool::new(false)),
        };
        result.icon_label.app_icon_size = app_icon_size_;
        result.icon_label.embedded_icon_enabled = embedded_icon_enabled_;

        // Worker selection.
        let config_null = config.is_null();
        let _ = config_null;
        let has_exec = config.get("exec").map(|v| v.is_string()).unwrap_or(false);
        let has_exec_if = config
            .get("exec-if")
            .map(|v| v.is_string())
            .unwrap_or(false);
        let interval_is_empty = match config.get("interval") {
            None | Some(serde_json::Value::Null) => true,
            _ => false,
        };
        let restart_is_empty = match config.get("restart-interval") {
            None | Some(serde_json::Value::Null) => true,
            _ => false,
        };
        let signal_is_set = match config.get("signal") {
            None | Some(serde_json::Value::Null) => false,
            _ => true,
        };

        if signal_is_set && interval_is_empty && restart_is_empty {
            result.waiting_worker(config);
        } else if result.icon_label.label_base.interval > std::time::Duration::ZERO {
            result.delay_worker(config);
        } else if has_exec {
            result.continuous_worker(config);
        }
        let _ = has_exec_if;
        result
    }

    pub fn set_output(&self, output: Res) {
        *locked(&self.output_) = output;
    }

    fn waiting_worker(&mut self, config: &serde_json::Value) {
        let output = Arc::clone(&self.output_);
        let dp = self.icon_label.label_base.base.dp.clone();
        let exec = config
            .get("exec")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let exec_if = config
            .get("exec-if")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let output_name = self.output_name_.clone();

        let mut thread = std::mem::take(&mut self.thread_);
        let handle = thread.handle();
        thread.set(move || {
            let mut can_update = true;
            if !exec_if.is_empty() {
                let res = command::exec_no_read(&exec_if);
                *locked(&output) = res.clone();
                if res.exit_code != 0 {
                    can_update = false;
                    dp.emit();
                }
            }
            if can_update {
                if !exec.is_empty() {
                    *locked(&output) = command::exec(&exec, &output_name);
                }
                dp.emit();
            }
            handle.sleep(); // `waitingWorker` uses `thread_.sleep()`.
        });
        self.thread_ = thread;
    }

    fn delay_worker(&mut self, config: &serde_json::Value) {
        let output = Arc::clone(&self.output_);
        let dp = self.icon_label.label_base.base.dp.clone();
        let exec = config
            .get("exec")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let exec_if = config
            .get("exec-if")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let output_name = self.output_name_.clone();
        let interval = self
            .icon_label
            .label_base
            .interval
            .max(std::time::Duration::from_millis(1));
        let has_exec = !exec.is_empty();
        let has_exec_if = !exec_if.is_empty();

        if !has_exec && !has_exec_if {
            dp.emit();
            return;
        }

        let mut thread = std::mem::take(&mut self.thread_);
        let handle = thread.handle();
        thread.set(move || {
            let mut can_update = true;
            if !exec_if.is_empty() {
                let res = command::exec_no_read(&exec_if);
                *locked(&output) = res.clone();
                if res.exit_code != 0 {
                    can_update = false;
                    dp.emit();
                }
            }
            if can_update {
                if !exec.is_empty() {
                    *locked(&output) = command::exec(&exec, &output_name);
                }
                dp.emit();
            }
            handle.sleep_for(interval);
        });
        self.thread_ = thread;
    }

    fn continuous_worker(&mut self, config: &serde_json::Value) {
        let output = Arc::clone(&self.output_);
        let dp = self.icon_label.label_base.base.dp.clone();
        let exec = config
            .get("exec")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let output_name = self.output_name_.clone();
        if exec.is_empty() {
            return;
        }

        // Stop any previous stream before replacing it.
        self.continuous_active_.store(false, Ordering::SeqCst);
        if let Some(previous) = self.continuous_stream_.take() {
            locked(&previous).stop();
        }
        if let Some(previous) = self.continuous_thread_.take() {
            let _ = previous.join();
        }
        let active = Arc::new(AtomicBool::new(true));
        let stream = Arc::new(Mutex::new(LineStream::new()));
        self.continuous_active_ = Arc::clone(&active);
        self.continuous_stream_ = Some(Arc::clone(&stream));

        let restart = config
            .get("restart-interval")
            .and_then(|v| v.as_f64())
            .filter(|value| *value > 0.0)
            .map(|seconds| std::time::Duration::from_secs_f64(seconds.clamp(0.001, 1_000_000.0)));
        let spawner_stream = Arc::clone(&stream);
        let spawner_active = Arc::clone(&active);
        let handle = std::thread::spawn(move || {
            run_custom_spawner(
                spawner_stream,
                output,
                dp,
                exec,
                output_name,
                restart,
                spawner_active,
            );
        });
        self.continuous_thread_ = Some(handle);
    }

    fn parse_output_raw(&mut self, output: &str, escape: bool) {
        let mut i = 0;
        for line in output.lines() {
            let validated_line = sanitize(line);
            match i {
                0 => {
                    if escape {
                        self.text_ = escape_markup(&validated_line);
                        self.tooltip_ = escape_markup(&validated_line);
                    } else {
                        self.text_ = validated_line.clone();
                        self.tooltip_ = validated_line;
                    }
                    self.class_.clear();
                }
                1 => {
                    if escape {
                        self.tooltip_ = escape_markup(&validated_line);
                    } else {
                        self.tooltip_ = validated_line;
                    }
                }
                2 => {
                    self.class_.push(validated_line);
                }
                _ => break,
            }
            i += 1;
        }
    }

    fn parse_output_json(&mut self, output: &str, escape: bool) {
        self.class_.clear();
        let parser = JsonParser::new();
        for line in output.lines() {
            let Ok(parsed) = parser.parse(line) else {
                continue;
            };
            let get_str = |key: &str| {
                parsed
                    .get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            let text = sanitize(&get_str("text"));
            let alt = sanitize(&get_str("alt"));
            let tooltip = sanitize(&get_str("tooltip"));
            self.text_ = if escape { escape_markup(&text) } else { text };
            self.alt_ = if escape { escape_markup(&alt) } else { alt };
            self.tooltip_ = if escape {
                escape_markup(&tooltip)
            } else {
                tooltip
            };
            match parsed.get("class") {
                Some(serde_json::Value::String(c)) => self.class_.push(sanitize(c)),
                Some(serde_json::Value::Array(items)) => {
                    for c in items {
                        if let Some(c) = c.as_str() {
                            self.class_.push(sanitize(c));
                        }
                    }
                }
                _ => {}
            }
            if let Some(p) = parsed.get("percentage").and_then(|v| v.as_f64()) {
                if p.is_finite() {
                    self.percentage_ = p.round() as i32;
                }
            } else {
                self.percentage_ = 0;
            }
            break;
        }
    }

    fn sync_classes(&mut self) {
        let module_widget = self.module_widget_.clone();
        for class in self.applied_classes_.drain(..) {
            if !class.is_empty() {
                module_widget.remove_css_class(&class);
            }
        }
        for class in &self.class_ {
            let class = class.trim();
            if class.is_empty() {
                continue;
            }
            module_widget.add_css_class(class);
            if !self.applied_classes_.iter().any(|applied| applied == class) {
                self.applied_classes_.push(class.to_string());
            }
        }
        let label = self.icon_label.label_base.label.widget();
        label.add_css_class("flat");
        label.add_css_class("text-button");
        self.icon_label.image.add_css_class("image-button");
    }

    pub fn update_inner(&mut self) {
        let config = self.icon_label.label_base.base.config.clone();

        let output_snapshot = locked(&self.output_).clone();

        let has_exec = config.get("exec").map(|v| v.is_string()).unwrap_or(false);
        let has_exec_if = config
            .get("exec-if")
            .map(|v| v.is_string())
            .unwrap_or(false);

        if (has_exec || has_exec_if)
            && (output_snapshot.out.is_empty() || output_snapshot.exit_code != 0)
        {
            hide_event_box(&self.icon_label);
        } else {
            let escape = config
                .get("escape")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let return_type = config
                .get("return-type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if return_type == "json" {
                self.parse_output_json(&output_snapshot.out, escape);
            } else {
                self.parse_output_raw(&output_snapshot.out, escape);
            }
            self.sync_classes();

            let mut args = ArgStore::new();
            // Upstream falls back to `{text}` when `{}` has no positional
            // argument; providing the text positionally gives the same result.
            args.push(self.text_.clone());
            args.add("text", self.text_.clone());
            args.add("alt", self.alt_.clone());
            let icon_name = if return_type == "json" {
                self.alt_.clone()
            } else {
                String::new()
            };
            let icons = vec![icon_name.clone()];
            args.add(
                "icon",
                self.icon_label.label_base.get_icon_with_alts(
                    self.percentage_.clamp(0, 100) as u16,
                    &icons,
                    0,
                ),
            );
            args.add("percentage", self.percentage_);

            let format = self.icon_label.label_base.format.clone();
            let rendered_str = format_args(&format, &args);

            let hide_empty_text = config
                .get("hide-empty-text")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let image_present = !self.image_path_.is_empty() || !self.image_name_.is_empty();

            if (hide_empty_text && self.text_.is_empty())
                || (rendered_str.is_empty() && !image_present)
            {
                hide_event_box(&self.icon_label);
            } else {
                self.icon_label.label_base.set_label_markup(&rendered_str);
                if self.icon_label.label_base.base.tooltip_enabled() {
                    let tooltip_markup = if self.tooltip_format_enabled_ {
                        let tooltip_format = config
                            .get("tooltip-format")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let mut t_args = ArgStore::new();
                        t_args.push(self.text_.clone());
                        t_args.add("text", self.text_.clone());
                        t_args.add("tooltip", self.tooltip_.clone());
                        t_args.add("alt", self.alt_.clone());
                        t_args.add(
                            "icon",
                            self.icon_label.label_base.get_icon_with_alts(
                                self.percentage_.clamp(0, 100) as u16,
                                &icons,
                                0,
                            ),
                        );
                        t_args.add("percentage", self.percentage_);
                        // NOTE: upstream tooltip `tooltip` arg is `tooltip_`
                        // field, not `tooltip_format`. We pass `self.tooltip_`.
                        format_args(&tooltip_format, &t_args)
                    } else if self.text_ == self.tooltip_ {
                        rendered_str.clone()
                    } else {
                        self.tooltip_.clone()
                    };
                    self.icon_label
                        .label_base
                        .set_tooltip_markup(&tooltip_markup);
                }
                show_event_box(&self.icon_label);
                if !self.image_path_.is_empty() {
                    let path = self.image_path_.clone();
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        // GTK4 `set_from_file`. GDK pixbuf `create_from_file`.
                        let texture =
                            crate::ui::gdk::Texture::from_filename(std::path::Path::new(&path));
                        match texture {
                            Ok(t) => {
                                self.icon_label.image.set_paintable(Some(&t));
                            }
                            Err(e) => {
                                log::warn!(
                                    "custom {}: failed to load image-path '{}': {}",
                                    self.name_,
                                    path,
                                    e
                                );
                            }
                        }
                    })) {
                        _ => {}
                    }
                } else if !self.image_name_.is_empty() {
                    self.icon_label.image.set_icon_name(Some(&self.image_name_));
                    self.icon_label
                        .image
                        .set_pixel_size(self.app_icon_size_ as i32);
                }
                self.icon_label
                    .label_base
                    .label
                    .set_visible(!rendered_str.is_empty());
                // AIconLabel::update hides the empty image widget so it does
                // not add `icon-spacing` before the label; custom image-path /
                // image-name is re-shown afterwards, matching upstream.
                self.icon_label.update_inner();
                if image_present {
                    self.icon_label.image.set_visible(true);
                }
                return;
            }
        }

        self.icon_label.label_base.base.update();
    }

    pub fn refresh(&mut self, signal: i32) {
        let configured = self
            .icon_label
            .label_base
            .base
            .config
            .get("signal")
            .and_then(|v| v.as_i64());
        if configured.is_some_and(|offset| signal == libc::SIGRTMIN() + offset as i32) {
            self.thread_.handle().wake_up();
        }
    }
    pub fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        let ret = self.icon_label.label_base.handle_toggle(e);
        if self.exec_on_event() {
            self.thread_.handle().wake_up();
        }
        ret
    }
    pub fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let ret = self.dispatch_base_scroll(dx, dy, smooth);
        if self.exec_on_event() {
            self.thread_.handle().wake_up();
        }
        ret
    }
    fn exec_on_event(&self) -> bool {
        self.icon_label
            .label_base
            .base
            .config
            .get("exec-on-event")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    }
}

fn run_custom_spawner(
    stream: Arc<Mutex<LineStream>>,
    output: Arc<Mutex<Res>>,
    dp: CoalescingDispatcher,
    exec: String,
    output_name: String,
    restart: Option<std::time::Duration>,
    active: Arc<AtomicBool>,
) {
    loop {
        if !active.load(Ordering::SeqCst) {
            return;
        }
        let output_for_output = Arc::clone(&output);
        let dp_for_output = dp.clone();
        let on_output = move |line: String| {
            *locked(&output_for_output) = Res {
                exit_code: 0,
                out: line,
            };
            dp_for_output.emit();
        };
        let output_for_exit = Arc::clone(&output);
        let dp_for_exit = dp.clone();
        let on_exit = move |exit_code: i32| {
            if exit_code != 0 {
                *locked(&output_for_exit) = Res {
                    exit_code,
                    out: String::new(),
                };
                dp_for_exit.emit();
                log::error!("custom: stopped unexpectedly, is it endless? (exit {exit_code})");
            }
        };
        let started = locked(&stream).start(&exec, &output_name, on_output, on_exit);
        if !started {
            *locked(&output) = Res {
                exit_code: 1,
                out: String::new(),
            };
            dp.emit();
            log::error!("custom: unable to start {exec}");
        } else {
            loop {
                if !active.load(Ordering::SeqCst) {
                    return;
                }
                if locked(&stream).worker_finished() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let Some(interval) = restart else {
            return;
        };
        let mut remaining = interval;
        while !remaining.is_zero() && active.load(Ordering::SeqCst) {
            let step = remaining.min(std::time::Duration::from_millis(50));
            std::thread::sleep(step);
            remaining = remaining.saturating_sub(step);
        }
    }
}

impl Drop for Custom {
    fn drop(&mut self) {
        self.continuous_active_.store(false, Ordering::SeqCst);
        if let Some(stream) = self.continuous_stream_.take() {
            locked(&stream).stop();
        }
        if let Some(thread) = self.continuous_thread_.take() {
            let _ = thread.join();
        }
    }
}

fn hide_event_box(icon_label: &AIconLabel) {
    icon_label.label_base.base.event_box.set_visible(false);
}
fn show_event_box(icon_label: &AIconLabel) {
    icon_label.label_base.base.event_box.set_visible(true);
}

impl IModule for Custom {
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
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        Custom::handle_toggle(self, e)
    }
    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        Custom::handle_scroll(self, dx, dy, smooth)
    }
    fn refresh(&mut self, signal: i32) {
        Custom::refresh(self, signal);
    }
    fn do_action(&mut self, _name: &str) {}
}

pub const MODULE_CLASS_REEXPORT: &str = MODULE_CLASS;

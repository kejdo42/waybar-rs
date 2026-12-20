// image.cpp / image.hpp — single + multiple image display, `exec`, interval, signal.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::a_module::{AModuleBase, IModule, MODULE_CLASS};
use crate::util::command;
use crate::util::sleeper_thread::SleeperThread;
use crate::util::tooltip::{limit_tooltip_markup, limit_tooltip_text};

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Debug)]
struct SendImage {
    path: String,
    width: i32,
    height: i32,
}

#[derive(Clone, Debug, Default)]
struct SingleFetched {
    image: Option<SendImage>,
    tooltip: String,
    current_scale: i32,
    pixbuf_scale_factor: i32,
}

#[derive(Clone, Debug)]
struct ImageData {
    path: String,
    marker: String,
    tooltip: String,
    on_click: String,
    image: Option<SendImage>,
}

fn config_size(size: Option<&serde_json::Value>) -> i32 {
    match size {
        None | Some(serde_json::Value::Null) => 16,
        Some(serde_json::Value::Number(n)) => {
            let Some(value) = n.as_i64() else {
                log::warn!(
                    "image: 'size' must be an integer between 1 and 8192, using the default 16"
                );
                return 16;
            };
            if value == 0 {
                16
            } else if value > 0 && value <= 8192 {
                value as i32
            } else {
                log::warn!(
                    "image: 'size' must be an integer between 1 and 8192, using the default 16"
                );
                16
            }
        }
        _ => {
            log::warn!("image: 'size' must be an integer between 1 and 8192, using the default 16");
            16
        }
    }
}

fn expand_home(path: &str) -> String {
    for prefix in ["~", "$HOME", "${HOME}"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            if rest.is_empty() || rest.starts_with('/') {
                if let Some(home) = dirs::home_dir() {
                    return format!("{}{}", home.to_string_lossy(), rest);
                }
            }
        }
    }
    path.to_string()
}

/// Validates the configured image path and records the requested render
/// size. Decoding and scaling happen in the engine image cache when the node
/// is painted, so no GDK pixbuf is needed.
fn load_image(path: &str, size: i32) -> Option<SendImage> {
    if path.is_empty() || size <= 0 {
        return None;
    }
    if !Path::new(path).is_file() {
        log::warn!("Failed to load image {path}");
        return None;
    }
    Some(SendImage {
        path: path.to_string(),
        width: size,
        height: size,
    })
}

fn set_image(image: &crate::ui::Image, send_image: Option<&SendImage>) {
    if let Some(send_image) = send_image {
        image.set_pixel_size(send_image.width.max(send_image.height));
        image.set_from_file(Some(Path::new(&send_image.path)));
        image.set_visible(true);
    } else {
        image.clear();
        image.set_visible(false);
    }
}

enum Strategy {
    Single {
        image: crate::ui::Image,
        box_: crate::ui::Box,
        config_: serde_json::Value,
        size_: i32,
        tooltip_enabled: bool,
        fetched: Arc<Mutex<SingleFetched>>,
    },
    Multiple {
        box_: crate::ui::Box,
        config_: serde_json::Value,
        size_: i32,
        fetched_images_data_: Arc<Mutex<Vec<ImageData>>>,
    },
}

impl Strategy {
    fn update(&mut self) -> bool {
        match self {
            Strategy::Single {
                image,
                box_,
                fetched,
                tooltip_enabled,
                ..
            } => {
                let current_scale = image.scale_factor().max(1);
                let snapshot = {
                    let mut lock = locked(fetched);
                    lock.current_scale = current_scale;
                    lock.clone()
                };
                if let Some(pixbuf) = &snapshot.image {
                    set_image(image, Some(pixbuf));
                    box_.set_tooltip_markup(if *tooltip_enabled && !snapshot.tooltip.is_empty() {
                        Some(snapshot.tooltip.as_str())
                    } else {
                        None
                    });
                    box_.remove_css_class("empty");
                } else {
                    image.clear();
                    image.set_visible(false);
                    box_.add_css_class("empty");
                }
                current_scale == snapshot.pixbuf_scale_factor.max(1)
            }
            Strategy::Multiple {
                box_,
                fetched_images_data_,
                ..
            } => {
                reset_box(box_);
                let images_data = locked(fetched_images_data_).clone();
                for data in images_data {
                    let mut tooltip = data.tooltip.clone();
                    limit_tooltip_text(&mut tooltip);
                    let has_onclick = !data.on_click.is_empty();
                    if has_onclick {
                        let button = crate::ui::Button::new();
                        let image = crate::ui::Image::new();
                        button.set_widget_name(&format!("button_{}", data.path));
                        button.add_css_class(&data.marker);
                        button.set_tooltip_text(if tooltip.is_empty() {
                            None
                        } else {
                            Some(&tooltip)
                        });
                        let on_click = data.on_click.clone();
                        button.connect_clicked(move |_| {
                            let _ = command::fork_exec(&on_click, "");
                        });
                        button.set_child(Some(&image));
                        box_.append(&button);
                        if let Some(pixbuf) = &data.image {
                            set_image(&image, Some(pixbuf));
                            button.set_visible(true);
                            box_.remove_css_class("empty");
                        } else {
                            button.set_visible(false);
                            image.clear();
                            image.set_visible(false);
                            box_.add_css_class("empty");
                        }
                    } else {
                        let image = crate::ui::Image::new();
                        image.set_widget_name(&data.path);
                        image.add_css_class(&data.marker);
                        image.set_tooltip_text(if tooltip.is_empty() {
                            None
                        } else {
                            Some(&tooltip)
                        });
                        box_.append(&image);
                        if let Some(pixbuf) = &data.image {
                            set_image(&image, Some(pixbuf));
                            box_.remove_css_class("empty");
                        } else {
                            image.clear();
                            image.set_visible(false);
                            box_.add_css_class("empty");
                        }
                    }
                }
                true
            }
        }
    }
}

fn reset_box(box_: &crate::ui::Box) {
    while let Some(child) = box_.first_child() {
        child.destroy();
    }
}

fn set_images_data(entries: &serde_json::Value, images_data: &mut Vec<ImageData>) {
    let serde_json::Value::Array(items) = entries else {
        log::error!("invalid input in images config -> {entries}");
        return;
    };
    for item in items {
        if !item.is_object() {
            log::error!("invalid input in images config -> {item}");
            return;
        }
        let path = item.get("path");
        let marker = item.get("marker");
        let tooltip = item.get("tooltip");
        let onclick = item.get("on-click");
        let path_string = path.and_then(|v| v.as_str()).unwrap_or("").to_string();
        let marker_string = marker.and_then(|v| v.as_str()).unwrap_or("").to_string();
        let has_tooltip_err = tooltip
            .map(|v| !v.is_null() && !v.is_string())
            .unwrap_or(false);
        let has_onclick_err = onclick
            .map(|v| !v.is_null() && !v.is_string())
            .unwrap_or(false);
        if path.and_then(|v| v.as_str()).is_none()
            || marker.and_then(|v| v.as_str()).is_none()
            || has_tooltip_err
            || has_onclick_err
            || !Path::new(&path_string).exists()
        {
            log::error!("invalid input in images config -> {item}");
            return;
        }
        let tooltip = match tooltip {
            Some(serde_json::Value::String(s)) if !s.is_empty() => s.clone(),
            _ => String::new(),
        };
        let on_click = onclick.and_then(|v| v.as_str()).unwrap_or("").to_string();
        images_data.push(ImageData {
            path: path_string,
            marker: marker_string,
            tooltip,
            on_click,
            image: None,
        });
    }
}

fn fetch_single_worker(
    config_: &serde_json::Value,
    size_: i32,
    fetched: &Arc<Mutex<SingleFetched>>,
) {
    let mut pixbuf_path = String::new();
    if let Some(p) = config_.get("path").and_then(|v| v.as_str()) {
        // Image output/path data are never passed through `wordexp`.
        let expanded = crate::config::Config::try_expand_path(p, "");
        pixbuf_path = if expanded.len() == 1 {
            expanded[0].clone()
        } else {
            p.to_string()
        };
    } else if let Some(exec) = config_.get("exec").and_then(|v| v.as_str()) {
        let res = command::exec(exec, "");
        let mut lines = res.out.lines();
        if let Some(line) = lines.next() {
            pixbuf_path = line.to_string();
        }
        if let Some(line) = lines.next() {
            let mut tooltip = line.to_string();
            limit_tooltip_markup(&mut tooltip);
            locked(fetched).tooltip = tooltip;
        }
        pixbuf_path = expand_home(&pixbuf_path);
    }

    let scale_factor = locked(fetched).current_scale.max(1);
    let image = load_image(&pixbuf_path, size_ * scale_factor);
    let mut lock = locked(fetched);
    lock.image = image;
    lock.pixbuf_scale_factor = scale_factor;
}

fn fetch_multiple_worker(
    config_: &serde_json::Value,
    size_: i32,
    fetched_images_data_: &Arc<Mutex<Vec<ImageData>>>,
) {
    let mut images_data = Vec::new();
    if let Some(entries) = config_.get("entries") {
        if !entries.is_null() {
            set_images_data(entries, &mut images_data);
        }
    } else if let Some(exec) = config_.get("exec").and_then(|v| v.as_str()) {
        let output = command::exec(exec, "").out;
        match serde_json::from_str::<serde_json::Value>(&output) {
            Ok(as_json) => set_images_data(&as_json, &mut images_data),
            Err(_) => log::error!("invalid json from exec {output}"),
        }
    } else {
        log::error!("no image files provded in config");
    }
    for data in &mut images_data {
        data.image = load_image(&data.path, size_);
    }
    *locked(fetched_images_data_) = images_data;
}

pub struct Image {
    pub base: AModuleBase,
    interval_: Duration,
    strategy_: Strategy,
    thread_: SleeperThread,
}

impl Image {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let base = AModuleBase::new(config, "image", id, true, false);
        let event_box = base.event_box.clone();

        let interval_ = match config.get("interval") {
            None | Some(serde_json::Value::Null) => Duration::MAX,
            Some(serde_json::Value::String(s)) if s == "once" => Duration::MAX,
            Some(serde_json::Value::Number(n)) => {
                let seconds = n.as_f64().unwrap_or(0.0);
                if seconds <= 0.0 {
                    Duration::MAX
                } else {
                    let clamped = seconds.clamp(0.001, 1e9);
                    Duration::from_millis((clamped * 1000.0) as u64)
                }
            }
            _ => Duration::MAX,
        };

        let strategy_ = if config
            .get("multiple")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let box_ = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 0);
            box_.set_widget_name("image");
            if !id.is_empty() {
                box_.add_css_class(id);
            }
            box_.add_css_class(MODULE_CLASS);
            event_box.append(&box_);
            Strategy::Multiple {
                box_,
                config_: config.clone(),
                size_: config_size(config.get("size")),
                fetched_images_data_: Arc::new(Mutex::new(Vec::new())),
            }
        } else {
            let box_ = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 0);
            let image = crate::ui::Image::new();
            box_.append(&image);
            box_.set_widget_name("image");
            if !id.is_empty() {
                box_.add_css_class(id);
            }
            box_.add_css_class(MODULE_CLASS);
            event_box.append(&box_);
            Strategy::Single {
                image,
                box_,
                config_: config.clone(),
                size_: config_size(config.get("size")),
                tooltip_enabled: config
                    .get("tooltip")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                fetched: Arc::new(Mutex::new(SingleFetched {
                    current_scale: 1,
                    pixbuf_scale_factor: 1,
                    ..SingleFetched::default()
                })),
            }
        };

        let mut result = Self {
            base,
            interval_,
            strategy_,
            thread_: SleeperThread::new(),
        };
        result.delay_worker();
        result
    }

    fn delay_worker(&mut self) {
        let dp = self.base.dp.clone();
        let interval = self.interval_;
        let mut thread = std::mem::take(&mut self.thread_);
        let handle = thread.handle();
        match &self.strategy_ {
            Strategy::Single {
                config_,
                size_,
                fetched,
                ..
            } => {
                let config_ = config_.clone();
                let size_ = *size_;
                let fetched = Arc::clone(fetched);
                thread.set(move || {
                    fetch_single_worker(&config_, size_, &fetched);
                    dp.emit();
                    sleep_image(&handle, interval);
                });
            }
            Strategy::Multiple {
                config_,
                size_,
                fetched_images_data_,
                ..
            } => {
                let config_ = config_.clone();
                let size_ = *size_;
                let fetched_images_data_ = Arc::clone(fetched_images_data_);
                thread.set(move || {
                    fetch_multiple_worker(&config_, size_, &fetched_images_data_);
                    dp.emit();
                    sleep_image(&handle, interval);
                });
            }
        }
        self.thread_ = thread;
    }

    pub fn refresh(&mut self, sig: i32) {
        if self
            .base
            .config
            .get("signal")
            .and_then(|v| v.as_i64())
            .map(|n| sig == libc::SIGRTMIN() + n as i32)
            .unwrap_or(false)
        {
            self.thread_.handle().wake_up();
        }
    }
}

fn sleep_image(handle: &crate::util::sleeper_thread::SleeperHandle, interval: Duration) {
    if interval == Duration::MAX {
        handle.sleep();
    } else {
        handle.sleep_for(interval.max(Duration::from_millis(1)));
    }
}

impl IModule for Image {
    fn base(&self) -> &AModuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }
    fn update(&mut self) {
        if !self.strategy_.update() {
            self.thread_.handle().wake_up();
        }
        self.base.update();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}
    fn refresh(&mut self, signal: i32) {
        Image::refresh(self, signal);
    }
}

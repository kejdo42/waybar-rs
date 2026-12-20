// custom_graph.cpp — `custom-graph/<name>`, percentage + tooltip, JSON/raw.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::a_graph::AGraph;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::coalescing_dispatcher::CoalescingDispatcher;
use crate::util::command::{self, Res};
use crate::util::command_line_stream::LineStream;
use crate::util::format::format as format_args;
use crate::util::format::ArgStore;
use crate::util::json::JsonParser;
use crate::util::sleeper_thread::SleeperThread;
use crate::util::tooltip::limit_tooltip_markup;

pub struct CustomGraph {
    pub graph_base: AGraph,
    pub name_: String,
    pub output_name_: String,
    pub id_: String,
    pub text_: String,
    pub alt_: String,
    pub tooltip_: String,
    pub class_: Vec<String>,
    pub percentage_: i32,
    pub tooltip_format_enabled_: bool,
    output_: Arc<Mutex<Res>>,
    thread_: SleeperThread,
    continuous_stream_: Option<Arc<Mutex<LineStream>>>,
    continuous_thread_: Option<std::thread::JoinHandle<()>>,
    continuous_active_: Arc<AtomicBool>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn parse_leading_number(input: &str) -> Option<f64> {
    let bytes = input.as_bytes();
    let mut start = 0usize;
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let mut i = start;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut digits = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut exponent = i + 1;
        if exponent < bytes.len() && (bytes[exponent] == b'+' || bytes[exponent] == b'-') {
            exponent += 1;
        }
        let mut exp_digits = 0usize;
        while exponent < bytes.len() && bytes[exponent].is_ascii_digit() {
            exponent += 1;
            exp_digits += 1;
        }
        if exp_digits > 0 {
            i = exponent;
        }
    }
    input[start..i].parse::<f64>().ok()
}

impl CustomGraph {
    pub fn new(name: &str, id: &str, config: &serde_json::Value, output_name: &str) -> Self {
        let graph_base = AGraph::new(config, &format!("custom-graph-{name}"), id, 0, false, false);

        let mut result = Self {
            graph_base,
            name_: name.to_string(),
            output_name_: output_name.to_string(),
            id_: id.to_string(),
            text_: String::new(),
            alt_: String::new(),
            tooltip_: String::new(),
            class_: Vec::new(),
            percentage_: 0,
            tooltip_format_enabled_: config
                .get("tooltip-format")
                .map(|v| v.is_string())
                .unwrap_or(false),
            output_: Arc::new(Mutex::new(Res {
                exit_code: 0,
                out: String::new(),
            })),
            thread_: SleeperThread::new(),
            continuous_stream_: None,
            continuous_thread_: None,
            continuous_active_: Arc::new(AtomicBool::new(false)),
        };

        if config.is_null() {
            log::warn!(
                "There is no configuration for 'custom-graph/{name}', element will be hidden"
            );
        }

        let has_exec = config.get("exec").map(|v| v.is_string()).unwrap_or(false);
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
        } else if result.graph_base.interval_ > std::time::Duration::ZERO {
            result.delay_worker(config);
        } else if has_exec {
            result.continuous_worker(config);
        }

        result
    }

    pub fn set_output(&self, output: Res) {
        *locked(&self.output_) = output;
    }

    fn worker_cycle(
        output: &Arc<Mutex<Res>>,
        dp: &crate::util::coalescing_dispatcher::CoalescingDispatcher,
        exec: &str,
        exec_if: &str,
        output_name: &str,
    ) {
        let mut can_update = true;
        if !exec_if.is_empty() {
            let res = command::exec_no_read(exec_if);
            *locked(output) = res.clone();
            if res.exit_code != 0 {
                can_update = false;
                dp.emit();
            }
        }
        if can_update {
            if !exec.is_empty() {
                *locked(output) = command::exec(exec, output_name);
            }
            dp.emit();
        }
    }

    fn waiting_worker(&mut self, config: &serde_json::Value) {
        let output = Arc::clone(&self.output_);
        let dp = self.graph_base.base.dp.clone();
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
            Self::worker_cycle(&output, &dp, &exec, &exec_if, &output_name);
            handle.sleep();
        });
        self.thread_ = thread;
    }

    fn delay_worker(&mut self, config: &serde_json::Value) {
        let output = Arc::clone(&self.output_);
        let dp = self.graph_base.base.dp.clone();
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
            .graph_base
            .interval_
            .max(std::time::Duration::from_millis(1));
        let mut thread = std::mem::take(&mut self.thread_);
        let handle = thread.handle();
        thread.set(move || {
            Self::worker_cycle(&output, &dp, &exec, &exec_if, &output_name);
            handle.sleep_for(interval);
        });
        self.thread_ = thread;
    }

    fn continuous_worker(&mut self, config: &serde_json::Value) {
        let output = Arc::clone(&self.output_);
        let dp = self.graph_base.base.dp.clone();
        let exec = config
            .get("exec")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let output_name = self.output_name_.clone();
        if exec.is_empty() {
            return;
        }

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
            run_custom_graph_spawner(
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

    fn parse_output_raw(&mut self, output: &str) {
        let escape = self
            .graph_base
            .base
            .config
            .get("escape")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let maybe_escape = |value: &str| {
            if escape {
                super::custom::escape_markup(value)
            } else {
                value.to_string()
            }
        };
        let mut i = 0;
        for line in output.lines() {
            match i {
                0 => {
                    self.text_ = maybe_escape(line);
                    self.tooltip_ = maybe_escape(line);
                    self.class_.clear();
                    // Derive the graph value from the first line's leading
                    // numeric value (raw/i3blocks output has no percentage key).
                    let mut value = line;
                    if let Some(stripped) = value.strip_suffix('%') {
                        value = stripped;
                    }
                    self.percentage_ = parse_leading_number(value)
                        .filter(|parsed| !parsed.is_nan())
                        .map(|parsed| parsed.round().clamp(0.0, 100.0) as i32)
                        .unwrap_or(0);
                }
                1 => {
                    self.tooltip_ = maybe_escape(line);
                }
                2 => {
                    self.class_.push(line.to_string());
                }
                _ => break,
            }
            i += 1;
        }
    }

    fn parse_output_json(&mut self, output: &str) {
        let escape = self
            .graph_base
            .base
            .config
            .get("escape")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let maybe_escape = |value: &str| {
            if escape {
                super::custom::escape_markup(value)
            } else {
                value.to_string()
            }
        };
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
            self.text_ = maybe_escape(&get_str("text"));
            self.alt_ = maybe_escape(&get_str("alt"));
            self.tooltip_ = maybe_escape(&get_str("tooltip"));
            match parsed.get("class") {
                Some(serde_json::Value::String(c)) => self.class_.push(c.clone()),
                Some(serde_json::Value::Array(items)) => {
                    for c in items {
                        if let Some(c) = c.as_str() {
                            self.class_.push(c.to_string());
                        }
                    }
                }
                _ => {}
            }
            if let Some(p) = parsed.get("percentage").and_then(|v| v.as_f64()) {
                self.percentage_ = p.round() as i32;
            } else {
                self.percentage_ = 0;
            }
            break;
        }
    }

    pub fn update_inner(&mut self) {
        let config = self.graph_base.base.config.clone();
        let output_snapshot = locked(&self.output_).clone();

        let has_exec = config.get("exec").map(|v| v.is_string()).unwrap_or(false);
        let has_exec_if = config
            .get("exec-if")
            .map(|v| v.is_string())
            .unwrap_or(false);

        if (has_exec || has_exec_if)
            && (output_snapshot.out.is_empty() || output_snapshot.exit_code != 0)
        {
            self.graph_base.base.event_box.set_visible(false);
        } else {
            if config.get("return-type").and_then(|v| v.as_str()) == Some("json") {
                self.parse_output_json(&output_snapshot.out);
            } else {
                self.parse_output_raw(&output_snapshot.out);
            }

            self.graph_base.add_value(self.percentage_);

            if self.graph_base.base.tooltip_enabled() {
                let graph_widget = self.graph_base.graph.clone();
                if self.tooltip_format_enabled_ {
                    let tooltip_format = config
                        .get("tooltip-format")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let mut args = ArgStore::new();
                    args.add("text", self.text_.clone());
                    args.add("alt", self.alt_.clone());
                    args.add("percentage", self.percentage_);
                    let mut tooltip = format_args(&tooltip_format, &args);
                    limit_tooltip_markup(&mut tooltip);
                    graph_widget.set_tooltip_markup(Some(&tooltip));
                } else {
                    let mut tooltip = self.tooltip_.clone();
                    limit_tooltip_markup(&mut tooltip);
                    if graph_widget
                        .tooltip_markup()
                        .map(|s| s.to_string())
                        .unwrap_or_default()
                        != tooltip
                    {
                        graph_widget.set_tooltip_markup(Some(&tooltip));
                    }
                }
            }
            // classes: keep the id class, replace script classes, and always
            // add flat + module like upstream CustomGraph::update.
            let classes = self.graph_base.graph.css_classes();
            for c in classes {
                if c == self.id_ {
                    continue;
                }
                self.graph_base.graph.remove_css_class(&c);
            }
            for c in &self.class_ {
                let c = c.trim();
                if !c.is_empty() {
                    self.graph_base.graph.add_css_class(c);
                }
            }
            self.graph_base.graph.add_css_class("flat");
            self.graph_base
                .graph
                .add_css_class(crate::a_module::MODULE_CLASS);
            self.graph_base.base.event_box.set_visible(true);
        }
        self.graph_base.base.update();
    }

    pub fn refresh(&mut self, sig: i32) {
        let configured = self
            .graph_base
            .base
            .config
            .get("signal")
            .and_then(|v| v.as_i64());
        if configured.is_some_and(|offset| sig == libc::SIGRTMIN() + offset as i32) {
            self.thread_.handle().wake_up();
        }
    }
    pub fn handle_event(&mut self) {
        let exec_on_event = self
            .graph_base
            .base
            .config
            .get("exec-on-event")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if exec_on_event {
            self.thread_.handle().wake_up();
        }
    }
    pub fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        let ret = self.graph_base.base.handle_toggle(e);
        self.handle_event();
        ret
    }
    pub fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let ret = self.dispatch_base_scroll(dx, dy, smooth);
        self.handle_event();
        ret
    }
}

impl IModule for CustomGraph {
    fn base(&self) -> &AModuleBase {
        &self.graph_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.graph_base.base
    }
    fn update(&mut self) {
        self.update_inner();
    }
    fn widget(&self) -> &crate::ui::Widget {
        self.graph_base.widget()
    }
    fn do_action(&mut self, _name: &str) {}
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        CustomGraph::handle_toggle(self, e)
    }
    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        CustomGraph::handle_scroll(self, dx, dy, smooth)
    }
    fn refresh(&mut self, signal: i32) {
        CustomGraph::refresh(self, signal);
    }
}

impl Drop for CustomGraph {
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

fn run_custom_graph_spawner(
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
                log::error!(
                    "custom-graph: stopped unexpectedly, is it endless? (exit {exit_code})"
                );
            }
        };
        let started = locked(&stream).start(&exec, &output_name, on_output, on_exit);
        if !started {
            *locked(&output) = Res {
                exit_code: 1,
                out: String::new(),
            };
            dp.emit();
            log::error!("custom-graph: unable to start {exec}");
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

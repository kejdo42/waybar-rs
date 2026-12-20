// AGraph.cpp / AGraph.hpp — LINE / BAR / GAUGE mini graphs.
//
// The graph payload lives on the engine DOM node and is painted by the
// renderer, replacing the old Cairo/GtkDrawingArea draw callback.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use crate::a_module::{AModuleBase, IModule, MODULE_CLASS};
use crate::util::command;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GraphType {
    #[default]
    Line,
    Bar,
    Gauge,
}

pub struct AGraph {
    pub base: AModuleBase,
    pub graph: crate::ui::DrawingArea,
    pub values_: Rc<RefCell<VecDeque<i32>>>,
    pub datapoints_: Rc<Cell<u16>>,
    pub graph_type_: Rc<Cell<GraphType>>,
    pub interval_: std::time::Duration,
    pub submenus_: std::collections::HashMap<String, glib::Object>,
    pub menu_actions_map_: std::collections::HashMap<String, String>,
}

impl AGraph {
    pub fn new(
        config: &serde_json::Value,
        name: &str,
        id: &str,
        interval: u16,
        enable_click: bool,
        enable_scroll: bool,
    ) -> Self {
        let mut base = AModuleBase::new(
            config,
            name,
            id,
            config
                .get("format-alt")
                .map(|v| v.is_string())
                .unwrap_or(false)
                || config.get("menu").map(|v| v.is_string()).unwrap_or(false)
                || enable_click,
            enable_scroll,
        );

        let interval_ = if config.get("interval").and_then(|v| v.as_str()) == Some("once") {
            std::time::Duration::MAX
        } else if let Some(value) = config.get("interval").and_then(|v| v.as_f64()) {
            std::time::Duration::from_millis((value.clamp(0.001, 1e9) * 1000.0) as i64 as u64)
        } else if interval == 0 {
            std::time::Duration::ZERO
        } else {
            std::time::Duration::from_secs(u64::from(interval))
        };

        let graph = crate::ui::DrawingArea::new();
        graph.set_widget_name(name);
        if !id.is_empty() {
            graph.add_css_class(id);
        }
        graph.add_css_class(MODULE_CLASS);

        let width = config
            .get("width")
            .and_then(|v| v.as_u64())
            .map(|w| w as i32)
            .unwrap_or(100);
        graph.set_size_request(width, -1);

        let mut datapoints_val: u16 = 20;
        if let Some(dp) = config.get("datapoints").and_then(|v| v.as_u64()) {
            if dp > 0 {
                datapoints_val = dp as u16;
            }
        }

        let mut graph_type_val = GraphType::Line;
        if let Some(type_str) = config.get("graph_type").and_then(|v| v.as_str()) {
            match type_str {
                "line" => graph_type_val = GraphType::Line,
                "bar" => graph_type_val = GraphType::Bar,
                "gauge" => graph_type_val = GraphType::Gauge,
                _ => {}
            }
        }

        let values_: Rc<RefCell<VecDeque<i32>>> = Rc::new(RefCell::new(VecDeque::new()));
        let datapoints_ = Rc::new(Cell::new(datapoints_val));
        let graph_type_ = Rc::new(Cell::new(graph_type_val));

        graph.init_graph(
            match graph_type_val {
                GraphType::Line => waybar_engine::dom::GraphType::Line,
                GraphType::Bar => waybar_engine::dom::GraphType::Bar,
                GraphType::Gauge => waybar_engine::dom::GraphType::Gauge,
            },
            datapoints_val,
        );

        base.event_box.append(&graph);

        if config.get("menu").map(|v| v.is_string()).unwrap_or(false) {
            base.menu_ = crate::a_module::build_menu(config);
            if base.menu_.is_none() {
                log::warn!("Error while creating the menu for graph: menu-file missing or invalid");
            }
        }

        Self {
            base,
            graph,
            values_,
            datapoints_,
            graph_type_,
            interval_,
            submenus_: std::collections::HashMap::new(),
            menu_actions_map_: std::collections::HashMap::new(),
        }
    }

    pub fn add_value(&mut self, n: i32) {
        let datapoints = usize::from(self.datapoints_.get());
        {
            let mut values = self.values_.borrow_mut();
            if datapoints > 0 && values.len() >= datapoints {
                values.pop_front();
            }
            values.push_back(n);
        }
        let values: Vec<i32> = self.values_.borrow().iter().copied().collect();
        self.graph.set_graph_values(&values);
    }
}

/// `handleGtkMenuEvent`.
pub fn handle_gtk_menu_event(_menuitem: &glib::Object, data: &str) {
    let _res = command::exec(data, "GtkMenu");
}

impl IModule for AGraph {
    fn base(&self) -> &AModuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }
    fn update(&mut self) {
        self.graph.queue_draw();
        self.base.update();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, name: &str) {
        let _ = name;
    }
}

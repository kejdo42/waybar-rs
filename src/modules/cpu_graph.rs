// cpu_graph.cpp — CPU usage `AGraph`.

use crate::a_graph::AGraph;
use crate::a_module::{AModuleBase, IModule};
use crate::modules::cpu_usage::CpuUsage;
use crate::util::sleeper_thread::SleeperThread;

pub struct CpuGraph {
    pub graph_base: AGraph,
    prev_times_: Vec<(u64, u64)>,
    thread_: SleeperThread,
}

impl CpuGraph {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let graph_base = AGraph::new(config, "cpu_graph", id, 5, false, false);

        let mut result = Self {
            graph_base,
            prev_times_: Vec::new(),
            thread_: SleeperThread::new(),
        };

        // `thread_`. `dp.emit; sleep_for(interval_);`. `interval_` from AGraph.
        let dp = result.graph_base.base.dp.clone();
        let interval = result
            .graph_base
            .interval_
            .max(std::time::Duration::from_millis(1));
        let handle = result.thread_.handle();
        let mut thread = std::mem::take(&mut result.thread_);
        thread.set(move || {
            dp.emit();
            handle.sleep_for(interval);
        });
        result.thread_ = thread;

        result
    }

    pub fn update_inner(&mut self) {
        let (cpu_usage, _tooltip) = CpuUsage::get_cpu_usage(&mut self.prev_times_);
        let total = if cpu_usage.is_empty() {
            0
        } else {
            cpu_usage[0]
        };
        self.graph_base.add_value(i32::from(total));
        IModule::update(&mut self.graph_base);
    }
}

impl IModule for CpuGraph {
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
}

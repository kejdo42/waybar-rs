// pipewire_backend.cpp — shared PipeWire registry watcher for privacy nodes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use pipewire::node::Node;
use pipewire::proxy::{ProxyListener, ProxyT};
use pipewire::registry::{GlobalObject, Listener as RegistryListener, RegistryRc};
use pipewire::spa::utils::dict::DictRef;
use pipewire::types::ObjectType;

use crate::util::pipewire::privacy_node_info::{PWPrivacyNodeInfo, PrivacyNodeType};
use crate::util::safe_signal::SafeSignal;

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct PipewireBackend {
    pub privacy_nodes_changed_signal_event: SafeSignal<()>,
    /// `id -> info`; guarded by `mutex_`.
    pub privacy_nodes: Arc<Mutex<HashMap<u32, PWPrivacyNodeInfo>>>,
    pub mutex_: Arc<Mutex<()>>, // parity; `privacy_nodes` has its own guard
    // Keep PipeWire objects alive.
    _thread_loop: pipewire::thread_loop::ThreadLoopRc,
    _context: pipewire::context::ContextRc,
    _core: pipewire::core::CoreRc,
    _registry: RegistryRc,
    _listener: RegistryListener,
    _nodes: Rc<RefCell<HashMap<u32, Node>>>,
    _node_listeners: Rc<RefCell<HashMap<u32, Box<dyn pipewire::proxy::Listener>>>>,
    _proxy_listeners: Rc<RefCell<HashMap<u32, ProxyListener>>>,
}

impl PipewireBackend {
    pub fn get_instance() -> anyhow::Result<Self> {
        Self::new()
    }

    pub fn new() -> anyhow::Result<Self> {
        // SAFETY: `ThreadLoopRc::new` requires exclusive construction of the
        // PipeWire thread loop; no other thread touches it until `start()`.
        let thread_loop = unsafe {
            pipewire::thread_loop::ThreadLoopRc::new(Some("waybar"), None)
                .map_err(|e| anyhow::anyhow!("pw_thread_loop_new() failed.: {e}"))?
        };

        let _guard = thread_loop.lock();

        let context = pipewire::context::ContextRc::new(&thread_loop, None)
            .map_err(|err| anyhow::anyhow!("pw_context_new() failed: {err}"))?;
        let core = context
            .connect_rc(None)
            .map_err(|err| anyhow::anyhow!("pw_context_connect() failed: {err}"))?;
        let registry = core
            .get_registry_rc()
            .map_err(|err| anyhow::anyhow!("pw_core_get_registry() failed: {err}"))?;

        let shared: Arc<Mutex<HashMap<u32, PWPrivacyNodeInfo>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let signal = SafeSignal::new();

        let nodes: Rc<RefCell<HashMap<u32, Node>>> = Rc::new(RefCell::new(HashMap::new()));
        let node_listeners: Rc<RefCell<HashMap<u32, Box<dyn pipewire::proxy::Listener>>>> =
            Rc::new(RefCell::new(HashMap::new()));
        let proxy_listeners: Rc<RefCell<HashMap<u32, ProxyListener>>> =
            Rc::new(RefCell::new(HashMap::new()));

        let registry_weak = registry.downgrade();

        let listener = registry
            .add_listener_local()
            .global({
                let shared = Arc::clone(&shared);
                let signal = signal.clone();
                let registry_weak = registry_weak;
                let nodes = Rc::clone(&nodes);
                let node_listeners = Rc::clone(&node_listeners);
                let proxy_listeners = Rc::clone(&proxy_listeners);
                move |global| {
                    handle_registry_event_global(
                        global,
                        &registry_weak,
                        &nodes,
                        &node_listeners,
                        &proxy_listeners,
                        &shared,
                        &signal,
                    );
                }
            })
            .global_remove({
                let shared = Arc::clone(&shared);
                let signal = signal.clone();
                let nodes = Rc::clone(&nodes);
                let node_listeners = Rc::clone(&node_listeners);
                let proxy_listeners = Rc::clone(&proxy_listeners);
                move |id| {
                    handle_registry_event_global_remove(
                        id,
                        &nodes,
                        &node_listeners,
                        &proxy_listeners,
                        &shared,
                        &signal,
                    );
                }
            })
            .register();

        // Release the lock, then start the thread.
        drop(_guard);
        thread_loop.start();
        let _guard = thread_loop.lock();
        drop(_guard);

        Ok(Self {
            privacy_nodes_changed_signal_event: signal,
            privacy_nodes: shared,
            mutex_: Arc::new(Mutex::new(())),
            _thread_loop: thread_loop,
            _context: context,
            _core: core,
            _registry: registry,
            _listener: listener,
            _nodes: nodes,
            _node_listeners: node_listeners,
            _proxy_listeners: proxy_listeners,
        })
    }

    pub fn handle_registry_event_global(
        &self,
        id: u32,
        permissions: u32,
        type_: &str,
        version: u32,
        props: Option<&DictRef>,
    ) {
        // Retained for API parity; events are dispatched through the PipeWire
        // listener registered in `new`. Re-dispatching here would double-apply.
        let _ = (id, permissions, type_, version, props);
    }

    pub fn handle_registry_event_global_remove(&self, id: u32) {
        let _ = id;
    }
}

fn handle_registry_event_global(
    global: &GlobalObject<&DictRef>,
    registry_weak: &pipewire::registry::RegistryWeak,
    nodes: &Rc<RefCell<HashMap<u32, Node>>>,
    node_listeners: &Rc<RefCell<HashMap<u32, Box<dyn pipewire::proxy::Listener>>>>,
    proxy_listeners: &Rc<RefCell<HashMap<u32, ProxyListener>>>,
    shared: &Arc<Mutex<HashMap<u32, PWPrivacyNodeInfo>>>,
    signal: &SafeSignal<()>,
) {
    if global.type_ != ObjectType::Node {
        return;
    }
    let Some(props) = global.props else { return };

    let media_class = props
        .get(*pipewire::keys::MEDIA_CLASS)
        .unwrap_or("")
        .to_string();
    // Applications may append a qualifier to their stream's class
    // (Stream/Input/Audio/Internal).
    let media_type = if media_class.starts_with("Stream/Input/Video") {
        PrivacyNodeType::VideoInput
    } else if media_class.starts_with("Stream/Input/Audio") {
        PrivacyNodeType::AudioInput
    } else if media_class.starts_with("Stream/Output/Audio") {
        PrivacyNodeType::AudioOutput
    } else {
        return;
    };

    let Some(registry) = registry_weak.upgrade() else {
        return;
    };
    let node = match registry.bind::<Node, _>(global) {
        Ok(node) => node,
        Err(_) => return,
    };

    let id = global.id;

    let node_listener = {
        let shared_for_info = Arc::clone(shared);
        let signal_for_info = signal.clone();
        node.add_listener_local()
            .info(move |info| {
                let mut map = locked(&shared_for_info);
                if let Some(pni) = map.get_mut(&id) {
                    pni.handle_node_event_info(info);
                }
                drop(map);
                signal_for_info.emit(());
            })
            .register()
    };

    let proxy_listener = node
        .upcast_ref()
        .add_listener_local()
        .destroy(|| { /* hooks removed automatically on drop */ })
        .register();

    let pni = PWPrivacyNodeInfo {
        type_: media_type,
        id,
        media_class,
        ..PWPrivacyNodeInfo::default()
    };

    proxy_listeners.borrow_mut().insert(id, proxy_listener);
    node_listeners
        .borrow_mut()
        .insert(id, Box::new(node_listener));
    nodes.borrow_mut().insert(id, node);
    locked(shared).insert(id, pni);
}

fn handle_registry_event_global_remove(
    id: u32,
    nodes: &Rc<RefCell<HashMap<u32, Node>>>,
    node_listeners: &Rc<RefCell<HashMap<u32, Box<dyn pipewire::proxy::Listener>>>>,
    proxy_listeners: &Rc<RefCell<HashMap<u32, ProxyListener>>>,
    shared: &Arc<Mutex<HashMap<u32, PWPrivacyNodeInfo>>>,
    signal: &SafeSignal<()>,
) {
    {
        locked(shared).remove(&id);
    }

    signal.emit(());

    // libpipewire leaves destroying a removed global's proxy to us. Only
    // destroy it once the listeners have dropped the node.
    proxy_listeners.borrow_mut().remove(&id);
    node_listeners.borrow_mut().remove(&id);
    nodes.borrow_mut().remove(&id); // drop `Node`, which calls `pw_proxy_destroy`.
}

impl Drop for PipewireBackend {
    fn drop(&mut self) {
        let _guard = self._thread_loop.lock();

        // Destroy proxies.
        for (_id, node) in self._nodes.borrow_mut().drain() {
            drop(node);
        }
        self._proxy_listeners.borrow_mut().clear();
        self._node_listeners.borrow_mut().clear();
        locked(&self.privacy_nodes).clear();

        // Listener `_listener` drops with `self`. Registry/core/context/thread
        // loop fields drop in reverse declaration order; `_registry` before
        // `_core`. We must stop the thread before tearing down.
        drop(_guard);
        self._thread_loop.stop();
    }
}

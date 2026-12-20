// privacy/privacy.cpp — privacy indicators for audio, location and sharing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::a_module::{AModuleBase, IModule};
use crate::util::geoclue_backend::GeoClueBackend;
use crate::util::pipewire::pipewire_backend::PipewireBackend;
use crate::util::pipewire::privacy_node_info::{
    PWPrivacyNodeInfo, PrivacyNodeState, PrivacyNodeType,
};

use super::privacy_item::PrivacyItem;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct PrivacyNodes {
    screenshare: Vec<PWPrivacyNodeInfo>,
    audio_in: Vec<PWPrivacyNodeInfo>,
    audio_out: Vec<PWPrivacyNodeInfo>,
    location_in_use: bool,
}

struct IgnoreEntry {
    node_type: PrivacyNodeType,
    name: String,
}

fn parse_ignore(config: &serde_json::Value) -> Vec<IgnoreEntry> {
    let mut ignore = Vec::new();
    let Some(items) = config.get("ignore").and_then(|v| v.as_array()) else {
        return ignore;
    };
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let (Some(kind), Some(name)) = (
            object.get("type").and_then(|v| v.as_str()),
            object.get("name").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let node_type = match kind {
            "screenshare" => PrivacyNodeType::VideoInput,
            "audio-in" => PrivacyNodeType::AudioInput,
            "audio-out" => PrivacyNodeType::AudioOutput,
            "location" => PrivacyNodeType::Location,
            _ => continue,
        };
        ignore.push(IgnoreEntry {
            node_type,
            name: name.to_string(),
        });
    }
    ignore
}

/// Rebuild the filtered node lists from the shared PipeWire node table,
/// mirroring `Privacy::onPWPrivacyNodesChanged`.
fn refresh_pw_nodes(
    node_map: &Mutex<std::collections::HashMap<u32, PWPrivacyNodeInfo>>,
    shared: &Mutex<PrivacyNodes>,
    ignore: &[IgnoreEntry],
    ignore_monitor: bool,
) {
    let mut screenshare = Vec::new();
    let mut audio_in = Vec::new();
    let mut audio_out = Vec::new();

    {
        let nodes = locked(node_map);
        for node in nodes.values() {
            // `stream.monitor` is an audio capture hint and means nothing for
            // video streams.
            if ignore_monitor && node.is_monitor && node.type_ == PrivacyNodeType::AudioInput {
                continue;
            }
            if ignore
                .iter()
                .any(|entry| entry.node_type == node.type_ && entry.name == node.node_name)
            {
                continue;
            }
            if node.state != PrivacyNodeState::Running {
                continue;
            }
            match node.type_ {
                PrivacyNodeType::VideoInput => screenshare.push(node.clone()),
                PrivacyNodeType::AudioInput => audio_in.push(node.clone()),
                PrivacyNodeType::AudioOutput => audio_out.push(node.clone()),
                _ => {}
            }
        }
    }

    let mut state = locked(shared);
    state.screenshare = screenshare;
    state.audio_in = audio_in;
    state.audio_out = audio_out;
}

pub struct Privacy {
    pub base: AModuleBase,
    #[allow(dead_code, reason = "kept as the widget container for privacy items")]
    box_: crate::ui::Box,
    items: Vec<PrivacyItem>,
    nodes: Arc<Mutex<PrivacyNodes>>,
    configured_types: Arc<Vec<PrivacyNodeType>>,
    visibility_generation: Arc<AtomicU64>,
    // Keep the shared watcher backends alive for the lifetime of the module.
    _pw_backend: PipewireBackend,
    _geoclue_backend: Arc<GeoClueBackend>,
}

impl Privacy {
    pub fn new(
        id: &str,
        config: &serde_json::Value,
        orientation: crate::ui::Orientation,
        pos: &str,
    ) -> anyhow::Result<Self> {
        let base = AModuleBase::new(config, "privacy", id, false, false);
        let box_ = crate::ui::Box::new(orientation, 0);
        box_.set_widget_name("privacy");
        base.event_box.append(&box_);

        let icon_spacing = config
            .get("icon-spacing")
            .and_then(|v| v.as_u64())
            .unwrap_or(4);
        box_.set_spacing(i32::try_from(icon_spacing).unwrap_or(i32::MAX));

        let icon_size = config
            .get("icon-size")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(20);

        let transition_duration = config
            .get("transition-duration")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(250);

        // Add screenshare, mic and location as default modules if none are
        // configured (or the configured array is empty).
        let default_modules = || -> Vec<serde_json::Value> {
            ["screenshare", "audio-in", "location"]
                .into_iter()
                .filter_map(|kind| {
                    let mut object = serde_json::Map::new();
                    object.insert(
                        "type".to_string(),
                        serde_json::Value::String(kind.to_string()),
                    );
                    Some(serde_json::Value::Object(object))
                })
                .collect()
        };
        let entries = match config.get("modules").and_then(|v| v.as_array()) {
            Some(entries) if !entries.is_empty() => entries.clone(),
            _ => default_modules(),
        };

        let mut items = Vec::new();
        let mut configured_types = Vec::new();
        for entry in &entries {
            let Some(module) = entry.as_object() else {
                continue;
            };
            let Some(kind) = module.get("type").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(item) = PrivacyItem::new(
                kind,
                entry,
                orientation,
                pos,
                icon_size,
                transition_duration,
            ) else {
                continue;
            };
            configured_types.push(item.privacy_type);
            box_.append(item.widget());
            items.push(item);
        }
        let configured_types = Arc::new(configured_types);

        let ignore = Arc::new(parse_ignore(config));
        let ignore_monitor = config
            .get("ignore-monitor")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let nodes = Arc::new(Mutex::new(PrivacyNodes::default()));
        let dp = base.dp.clone();

        let pw_backend = PipewireBackend::get_instance()?;
        let geoclue_backend = GeoClueBackend::get_instance();

        // Populate from whatever nodes PipeWire has already announced, then
        // follow changes.
        refresh_pw_nodes(&pw_backend.privacy_nodes, &nodes, &ignore, ignore_monitor);
        {
            let pw_nodes = Arc::clone(&pw_backend.privacy_nodes);
            let shared = Arc::clone(&nodes);
            let ignore = Arc::clone(&ignore);
            let dp = dp.clone();
            pw_backend
                .privacy_nodes_changed_signal_event
                .connect(move |()| {
                    refresh_pw_nodes(&pw_nodes, &shared, &ignore, ignore_monitor);
                    dp.emit();
                });
        }

        {
            let shared = Arc::clone(&nodes);
            let weak_gc = Arc::downgrade(&geoclue_backend);
            let dp = dp.clone();
            let generation = Arc::new(AtomicU64::new(0));
            geoclue_backend
                .in_use_changed_signal_event
                .connect(move |()| {
                    let Some(geo) = weak_gc.upgrade() else {
                        return;
                    };
                    let in_use = geo.location_in_use.load(Ordering::SeqCst);
                    let event_generation =
                        generation.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
                    if in_use {
                        locked(&shared).location_in_use = true;
                        dp.emit();
                    } else {
                        // The GeoClue service is really fast, so wait before
                        // hiding so the widget is visible for at least 3s.
                        let shared = Arc::clone(&shared);
                        let dp = dp.clone();
                        let generation = Arc::clone(&generation);
                        glib::timeout_add_seconds_local_once(3, move || {
                            if generation.load(Ordering::SeqCst) != event_generation {
                                return;
                            }
                            locked(&shared).location_in_use = false;
                            dp.emit();
                        });
                    }
                });
        }

        Ok(Self {
            base,
            box_,
            items,
            nodes,
            configured_types,
            visibility_generation: Arc::new(AtomicU64::new(0)),
            _pw_backend: pw_backend,
            _geoclue_backend: geoclue_backend,
        })
    }

    fn is_visible_now(&self) -> bool {
        let state = locked(&self.nodes);
        self.configured_types
            .iter()
            .any(|node_type| match node_type {
                PrivacyNodeType::VideoInput => !state.screenshare.is_empty(),
                PrivacyNodeType::AudioInput => !state.audio_in.is_empty(),
                PrivacyNodeType::AudioOutput => !state.audio_out.is_empty(),
                PrivacyNodeType::Location => state.location_in_use,
                PrivacyNodeType::None => false,
            })
    }

    pub fn update_inner(&mut self) {
        let state = locked(&self.nodes);
        let screenshare = state.screenshare.clone();
        let audio_in = state.audio_in.clone();
        let audio_out = state.audio_out.clone();
        let location_in_use = state.location_in_use;
        drop(state);

        for item in &mut self.items {
            let (in_use, nodes): (bool, &[PWPrivacyNodeInfo]) = match item.privacy_type {
                PrivacyNodeType::VideoInput => (!screenshare.is_empty(), &screenshare),
                PrivacyNodeType::AudioInput => (!audio_in.is_empty(), &audio_in),
                PrivacyNodeType::AudioOutput => (!audio_out.is_empty(), &audio_out),
                PrivacyNodeType::Location => (location_in_use, &[]),
                PrivacyNodeType::None => continue,
            };
            item.set_in_use(in_use, nodes);
        }

        // Hide the whole widget if none are in use.
        let is_visible = self.is_visible_now();
        let event_box = self.base.event_box.clone();
        if is_visible != event_box.is_visible() {
            let generation = self
                .visibility_generation
                .fetch_add(1, Ordering::SeqCst)
                .wrapping_add(1);
            if is_visible {
                event_box.set_visible(true);
            } else {
                // Wait until all privacy item revealers have finished their
                // hide animation before hiding the module.
                let shared = Arc::clone(&self.nodes);
                let configured = Arc::clone(&self.configured_types);
                let visibility_generation = Arc::clone(&self.visibility_generation);
                glib::timeout_add_local_once(
                    std::time::Duration::from_millis(
                        self.base
                            .config
                            .get("transition-duration")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(250),
                    ),
                    move || {
                        if visibility_generation.load(Ordering::SeqCst) != generation {
                            return;
                        }
                        let state = locked(&shared);
                        let visible = configured.iter().any(|node_type| match node_type {
                            PrivacyNodeType::VideoInput => !state.screenshare.is_empty(),
                            PrivacyNodeType::AudioInput => !state.audio_in.is_empty(),
                            PrivacyNodeType::AudioOutput => !state.audio_out.is_empty(),
                            PrivacyNodeType::Location => state.location_in_use,
                            PrivacyNodeType::None => false,
                        });
                        event_box.set_visible(visible);
                    },
                );
            }
        }

        self.base.update();
    }
}

impl IModule for Privacy {
    fn base(&self) -> &AModuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}
}

// privacy_node_info.hpp — per-node privacy info collected from PipeWire.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PrivacyNodeType {
    #[default]
    None,
    VideoInput,
    AudioInput,
    AudioOutput,
    Location,
}

/// `enum pw_node_state`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PrivacyNodeState {
    Error,
    Creating,
    #[default]
    Suspended,
    Idle,
    Running,
}

#[derive(Clone, Debug, Default)]
pub struct PWPrivacyNodeInfo {
    pub type_: PrivacyNodeType,
    pub id: u32,
    pub client_id: u32,
    pub state: PrivacyNodeState,
    pub media_class: String,
    pub media_name: String,
    pub node_name: String,
    pub application_name: String,
    pub is_monitor: bool,

    pub pipewire_access_portal_app_id: String,
    pub application_icon_name: String,
}

impl PWPrivacyNodeInfo {
    pub fn get_name(&self) -> String {
        let mut name = "Unknown Application".to_string();
        for item in [&self.application_name, &self.node_name] {
            if !item.is_empty() {
                name = item.clone();
                // C++ `name[0] = toupper(name[0])`.
                if let Some(first) = name.chars().next() {
                    let upper: String = first.to_uppercase().collect();
                    name.replace_range(..first.len_utf8(), &upper);
                }
                break;
            }
        }
        name
    }

    pub fn get_icon_name(&self) -> String {
        let name = "application-x-executable-symbolic";
        let candidates = [
            &self.application_icon_name,
            &self.pipewire_access_portal_app_id,
            &self.application_name,
            &self.node_name,
        ];
        for item in candidates {
            if !item.is_empty() && crate::util::gtk_icon::DefaultGtkIconThemeWrapper::has_icon(item)
            {
                return item.clone();
            }
        }
        name.to_string()
    }

    /// No hook removal needed; listeners are owned separately.
    pub fn handle_proxy_event_destroy(&self) {}

    pub fn handle_node_event_info(&mut self, info: &pipewire::node::NodeInfoRef) {
        self.state = match info.state() {
            pipewire::node::NodeState::Error(_) => PrivacyNodeState::Error,
            pipewire::node::NodeState::Creating => PrivacyNodeState::Creating,
            pipewire::node::NodeState::Suspended => PrivacyNodeState::Suspended,
            pipewire::node::NodeState::Idle => PrivacyNodeState::Idle,
            pipewire::node::NodeState::Running => PrivacyNodeState::Running,
        };

        let Some(props) = info.props() else { return };

        if let Some(value) = props.get(*pipewire::keys::CLIENT_ID) {
            self.client_id = value.trim_start().parse::<u32>().unwrap_or(0);
        }
        if let Some(value) = props.get(*pipewire::keys::MEDIA_NAME) {
            self.media_name = value.to_string();
        }
        if let Some(value) = props.get(*pipewire::keys::NODE_NAME) {
            self.node_name = value.to_string();
        }
        if let Some(value) = props.get(*pipewire::keys::APP_NAME) {
            self.application_name = value.to_string();
        }
        if let Some(value) = props.get("pipewire.access.portal.app_id") {
            self.pipewire_access_portal_app_id = value.to_string();
        }
        if let Some(value) = props.get(*pipewire::keys::APP_ICON_NAME) {
            self.application_icon_name = value.to_string();
        }
        if let Some(value) = props.get(*pipewire::keys::STREAM_MONITOR) {
            self.is_monitor = value == "true";
        }
    }
}

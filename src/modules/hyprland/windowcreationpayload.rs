// hyprland/windowcreationpayload — parsed window creation event.

#[derive(Clone, Debug, Default)]
pub struct WindowCreationPayload {
    pub address: String,
    pub class: String,
    pub title: String,
}

impl WindowCreationPayload {
    pub fn from_json(value: &serde_json::Value) -> Self {
        Self {
            address: value
                .get("address")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            class: value
                .get("class")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            title: value
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        }
    }
}

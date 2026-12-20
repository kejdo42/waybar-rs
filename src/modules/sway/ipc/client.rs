// sway/ipc/client.rs — typed convenience wrappers around `ipc::call`.

use super::ipc::call;

pub fn workspaces() -> anyhow::Result<serde_json::Value> {
    call(1, "")
}

pub fn focused_window() -> anyhow::Result<serde_json::Value> {
    call(9, "")
}

pub fn subscribe(events: &[&str]) -> anyhow::Result<serde_json::Value> {
    call(2, &serde_json::to_string(events)?)
}

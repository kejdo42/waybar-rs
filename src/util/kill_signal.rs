// kill_signal.hpp — SIGUSR1/SIGUSR2 actions.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillSignalAction {
    Toggle,
    Reload,
    Show,
    Hide,
    Noop,
}

pub const SIGNALACTION_DEFAULT_SIGUSR1: KillSignalAction = KillSignalAction::Toggle;
pub const SIGNALACTION_DEFAULT_SIGUSR2: KillSignalAction = KillSignalAction::Reload;

pub fn parse_action(value: &Value, default: KillSignalAction) -> KillSignalAction {
    match value.as_str() {
        Some("TOGGLE") => KillSignalAction::Toggle,
        Some("RELOAD") => KillSignalAction::Reload,
        Some("SHOW") => KillSignalAction::Show,
        Some("HIDE") => KillSignalAction::Hide,
        Some("NOOP") => KillSignalAction::Noop,
        _ => default,
    }
}

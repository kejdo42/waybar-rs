// mpd/state.cpp + state.inl — playback state and song metadata.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    Playing,
    Paused,
    Stopped,
    #[default]
    Disconnected,
}

impl State {
    pub fn from_mpd(value: &str) -> Self {
        match value {
            "play" => Self::Playing,
            "pause" => Self::Paused,
            "stop" => Self::Stopped,
            _ => Self::Disconnected,
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Disconnected => "disconnected",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Disconnected => "disconnected",
        }
    }
}

/// `mpd/state.inl` — compact duration formatting (`mm:ss`, `h:mm:ss`).
pub mod inl {
    pub fn format_duration(seconds: i64) -> String {
        let seconds = seconds.max(0);
        let hours = seconds / 3600;
        let minutes = (seconds % 3600) / 60;
        let secs = seconds % 60;
        if hours > 0 {
            format!("{hours}:{minutes:02}:{secs:02}")
        } else {
            format!("{minutes}:{secs:02}")
        }
    }
}

// mpd — Music Player Daemon module.

pub mod mpd;
pub mod state;
#[path = "state.inl.rs"]
pub mod state_inl;

pub use mpd::Mpd;

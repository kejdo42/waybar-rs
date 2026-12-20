//! Waybar-compatible status bar daemon for X11, built on the in-tree
//! `waybar-engine` renderer.
//!
//! Modules follow the Waybar upstream layout while using a GTK-free Rust
//! implementation.

pub mod a_app_icon_label;
pub mod a_graph;
pub mod a_icon_label;
pub mod a_label;
pub mod a_module;
pub mod a_slider;
pub mod bar;
pub mod client;
pub mod config;
pub mod factory;
pub mod group;
pub mod modules;
pub mod ui;
pub mod util;
pub mod x11;
pub mod x11_dock;

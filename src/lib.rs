//! Discover: a fast application launcher

pub mod app;
pub mod index;
pub mod logging;
pub mod search;
pub mod usn;

mod single_instance;
mod tray;
#[cfg(windows)]
mod win;

mod autostart;
mod cache;
mod config;
mod error;
mod identity;
mod layout;
mod providers;
mod ranking;
mod rules;
mod text;
mod theme;
mod ui;
mod watcher;

//! Windows shell integration
//!
//! Tray icon, startup registration, single instance and raw handle helpers.

pub(crate) mod autostart;
pub(crate) mod single_instance;
pub(crate) mod tray;
#[cfg(windows)]
pub(crate) mod win;

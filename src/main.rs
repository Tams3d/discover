//! Discover launcher entry point

// No console window in release builds; debug keeps it for panics and logs
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() {
    let _log_guard = discover::logging::init();
    discover::app::run();
}

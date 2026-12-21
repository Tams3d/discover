//! Discover launcher entry point

use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() {
    let _log_guard = discover::logging::init();
    discover::app::run();
}

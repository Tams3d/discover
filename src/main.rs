fn main() {
    let _log_guard = discover::logging::init();
    discover::app::run();
}

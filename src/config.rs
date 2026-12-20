//! Shared configuration constants.
//!
//! The typed, file-backed configuration lands in the next stage; this module
//! only owns the values both crates need today.

use std::time::Duration;

pub const WINDOW_WIDTH: f32 = 620.0;
pub const ROW_HEIGHT: f32 = 60.0;
pub const RESULT_HEIGHT: f32 = 56.0;
pub const MAX_RESULTS: usize = 8;
pub const SEARCH_DEBOUNCE: Duration = Duration::from_millis(35);

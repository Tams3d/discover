/// Errors produced by the search and indexing engine.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid index cache: {0}")]
    InvalidCache(&'static str),
    #[error("MFT error: {0}")]
    Mft(String),
}

/// Errors surfaced by the desktop application.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("registry error: {0}")]
    Registry(String),
    #[error("global hotkey: {0}")]
    Hotkey(String),
    #[error("window handle is not a Win32 handle")]
    WindowHandle,
    #[error("ShellExecuteW failed with code {0}")]
    Shell(i32),
}

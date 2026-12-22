/// Errors produced by the search and indexing engine
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid index cache: {0}")]
    InvalidCache(&'static str),
    #[error("MFT error: {0}")]
    Mft(String),
}

/// Errors surfaced by the desktop application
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
    #[error("cannot open {path}: {reason} (shell code {code})")]
    Shell {
        /// Code returned by ShellExecuteW
        code: i32,
        /// What was being opened
        path: String,
        /// Plain-language meaning of the code
        reason: &'static str,
    },
}

impl AppError {
    /// Builds a shell error with a plain-language reason
    pub fn shell(code: i32, path: impl Into<String>) -> Self {
        Self::Shell {
            code,
            path: path.into(),
            reason: shell_reason(code),
        }
    }
}

/// Plain-language meaning of a ShellExecuteW return code
fn shell_reason(code: i32) -> &'static str {
    match code {
        0 => "the system ran out of memory",
        2 => "the file was not found",
        3 => "the folder was not found",
        5 => "access was denied",
        8 => "there was not enough memory",
        26 => "the file could not be shared",
        27 => "the file association is incomplete",
        28 => "the operation timed out",
        29 => "the file could not be opened for editing",
        30 => "the file could not be written",
        31 => "no app is associated with this file",
        32 => "a required library is missing",
        _ => "the shell reported an error",
    }
}

#[cfg(test)]
#[path = "tests/error.rs"]
mod tests;

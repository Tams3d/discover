//! Small text helpers

use std::borrow::Cow;

/// Lowercases a name without allocating when nothing changes
///
/// ASCII names take a byte-wise path that skips the Unicode tables; a name
/// that is already lowercase is returned borrowed.
pub fn lowercase(name: &str) -> Cow<'_, str> {
    if !name.is_ascii() {
        return Cow::Owned(name.to_lowercase());
    }
    if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

#[cfg(test)]
#[path = "tests/text.rs"]
mod tests;

use super::*;

#[test]
fn directories_get_a_trailing_separator() {
    assert_eq!(display_path(r"C:\work\src", true), r"C:\work\src\");
    assert_eq!(
        display_path(r"C:\work\src\main.rs", false),
        r"C:\work\src\main.rs"
    );
    // Already terminated paths are left alone
    assert_eq!(display_path(r"C:\", true), r"C:\");
}

use super::*;

#[test]
fn trigger_tokens_split_from_the_query() {
    let query = Query::parse("f report.txt".to_owned(), |token| token == "f");
    assert_eq!(query.trigger.as_deref(), Some("f"));
    assert_eq!(query.text, "report.txt");

    // Only a leading known token is a trigger
    let query = Query::parse("report f".to_owned(), |token| token == "f");
    assert_eq!(query.trigger, None);
    assert_eq!(query.text, "report f");
}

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

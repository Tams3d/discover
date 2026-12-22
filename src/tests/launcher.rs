use super::*;

fn item(id: &str, kind: Kind, score: f32) -> Item {
    Item {
        id: ItemId(id.to_owned()),
        title: id.to_owned(),
        subtitle: None,
        score,
        kind,
        actions: Vec::new(),
    }
}

#[test]
fn apps_rank_before_higher_scoring_files() {
    let mut items = vec![
        item("folder", Kind::Folder, 1000.0),
        item("file", Kind::File, 990.0),
        item("app", Kind::App, 800.0),
    ];

    rank_items(&mut items);

    assert_eq!(items[0].id.0, "app");
    // Everything else keeps score order
    assert_eq!(items[1].id.0, "folder");
    assert_eq!(items[2].id.0, "file");
}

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

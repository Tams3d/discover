use super::*;

#[test]
fn shell_entries_have_no_reveal_action() {
    let shell = AppEntry {
        name: "Mail".to_owned(),
        name_lower: "mail".to_owned(),
        launch: "shell:AppsFolder\\mail".into(),
        shell: true,
        target: None,
        subtitle: "Windows app".to_owned(),
    };
    let actions = item(&shell, 900.0).actions;
    assert_eq!(actions.len(), 2);
    assert!(matches!(actions[0], Action::Open(_)));
    assert!(matches!(actions[1], Action::CopyText(_)));

    let file = AppEntry {
        name: "Editor".to_owned(),
        name_lower: "editor".to_owned(),
        launch: r"C:\Apps\Editor.lnk".into(),
        shell: false,
        target: Some(r"C:\Apps\Editor.exe".into()),
        subtitle: r"C:\Apps\Editor.lnk".to_owned(),
    };
    let actions = item(&file, 900.0).actions;
    assert_eq!(actions.len(), 3);
    assert!(matches!(actions[1], Action::RevealInFolder(_)));
}

#[cfg(windows)]
#[test]
fn finds_packaged_apps() {
    let apps = scan_apps().0;
    let packaged = apps.iter().filter(|app| app.shell).count();

    assert!(
        packaged > 0,
        "the Apps folder should contain at least one packaged app"
    );
}

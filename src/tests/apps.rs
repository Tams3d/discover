#[cfg(windows)]
#[test]
fn finds_packaged_apps() {
    let mut apps = Vec::new();
    super::packaged::scan_packaged_apps(&mut apps);

    assert!(
        !apps.is_empty(),
        "the Apps folder should contain at least one packaged app"
    );
    assert!(
        apps.iter()
            .all(|app| app.launch.starts_with("shell:AppsFolder\\"))
    );
}

#[cfg(windows)]
#[test]
fn finds_packaged_apps() {
    let apps = super::scan_apps().0;
    let packaged = apps
        .iter()
        .filter(|app| app.launch.starts_with("shell:AppsFolder\\"))
        .count();

    assert!(
        packaged > 0,
        "the Apps folder should contain at least one packaged app"
    );
}

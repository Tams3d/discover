use super::*;

fn entry(name: &str, path: &str) -> FileEntry {
    FileEntry {
        name: name.to_owned(),
        name_lower: name.to_lowercase(),
        path: path.to_owned(),
    }
}

#[test]
fn search_matches_names_case_insensitively_and_prioritizes() {
    let priority = vec![entry("Steam.exe", "C:\\Steam\\Steam.exe")];
    let regular = vec![
        entry("steam_api64.dll", "D:\\Game\\steam_api64.dll"),
        entry("video.mp4", "C:\\Users\\me\\Videos\\video.mp4"),
    ];

    let results = search(&priority, &regular, "STEAM", 2);
    let names = results
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Steam.exe", "steam_api64.dll"]);
}

#[test]
fn dot_directories_and_node_modules_are_pruned() {
    assert!(is_ignored_dir_name(".git"));
    assert!(is_ignored_dir_name("Node_Modules"));
    assert!(!is_ignored_dir_name("src"));
    assert!(path_has_ignored_dir(
        "C:\\repo\\node_modules\\pkg\\index.js"
    ));
    assert!(path_has_ignored_dir(
        "C:\\Users\\me\\.cargo\\bin\\cargo.exe"
    ));
    assert!(!path_has_ignored_dir("C:\\repo\\src\\main.rs"));
    // A dot *file* is not a directory and stays indexed.
    assert!(!path_has_ignored_dir("C:\\repo\\.env"));
}

#[test]
fn registry_hives_are_ignored() {
    assert!(is_registry_hive("C:\\Users\\me\\NTUSER.DAT", "NTUSER.DAT"));
    assert!(is_registry_hive(
        "C:\\Windows\\System32\\config\\SOFTWARE",
        "SOFTWARE"
    ));
    assert!(!is_registry_hive("C:\\tools\\software.exe", "software.exe"));
    assert!(!is_registry_hive("D:\\notes\\system.txt", "system.txt"));
}

#[cfg(windows)]
#[test]
fn gitignore_rules_ignore_matching_paths() {
    let mut builder = ignore::gitignore::GitignoreBuilder::new("C:\\repo");
    builder.add_line(None, "node_modules/").unwrap();
    builder.add_line(None, "*.log").unwrap();
    let mut matchers = HashMap::new();
    matchers.insert("C:\\repo".to_owned(), builder.build().unwrap());

    let rules = GitignoreRules { matchers };
    assert!(rules.is_ignored("C:\\repo\\node_modules\\pkg\\index.js", false));
    assert!(rules.is_ignored("C:\\repo\\debug.log", false));
    assert!(!rules.is_ignored("C:\\repo\\src\\main.rs", false));
}

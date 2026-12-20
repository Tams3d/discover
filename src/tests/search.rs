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

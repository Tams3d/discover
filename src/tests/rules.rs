use super::*;

fn rules() -> Rules {
    Rules::new(RulesConfig::default()).expect("default rules build")
}

fn plain() -> Attributes {
    Attributes::default()
}

#[test]
fn heavy_directory_is_pruned_but_keeps_its_row() {
    let rules = rules();
    assert_eq!(
        rules.decide(
            r"C:\work\node_modules",
            "node_modules",
            true,
            plain(),
            false
        ),
        Decision::Prune
    );
    // Subtree pruning is enforced by the walker and the tree builder, so the
    // decision for a child path does not repeat the ancestor scan
    assert_eq!(
        rules.decide(
            r"C:\work\node_modules\pkg\index.js",
            "index.js",
            false,
            plain(),
            false
        ),
        Decision::Keep
    );
}

#[test]
fn dot_and_hidden_directories_are_dropped() {
    let rules = rules();
    assert_eq!(
        rules.decide(r"C:\work\.hidden", ".hidden", true, plain(), false),
        Decision::Drop
    );
    let hidden = Attributes {
        hidden: true,
        system: false,
    };
    assert_eq!(
        rules.decide(r"C:\work\dir", "dir", true, hidden, false),
        Decision::Drop
    );
    // Hidden files are not hidden *directories* and stay searchable
    assert_eq!(
        rules.decide(r"C:\work\.env", ".env", false, plain(), false),
        Decision::Keep
    );
}

#[test]
fn priority_directories_win_over_exclusions() {
    let rules = rules();
    assert_eq!(
        rules.decide(
            r"C:\Users\me\Documents\node_modules",
            "node_modules",
            true,
            plain(),
            true
        ),
        Decision::Keep
    );
}

#[test]
fn full_path_rule_keeps_the_directory_row() {
    let rules = rules();
    assert_eq!(
        rules.decide(r"C:\Windows\WinSxS", "WinSxS", true, plain(), false),
        Decision::Prune
    );
    assert_eq!(
        rules.decide(
            r"C:\Windows\WinSxS\amd64\foo.dll",
            "foo.dll",
            false,
            plain(),
            false
        ),
        Decision::Drop
    );
}

#[test]
fn glob_rules_match_at_any_depth() {
    let rules = rules();
    assert_eq!(
        rules.decide(r"C:\a\b\foo.tmp", "foo.tmp", false, plain(), false),
        Decision::Drop
    );
    assert_eq!(
        rules.decide(r"C:\a\b\ntuser.dat", "ntuser.dat", false, plain(), false),
        Decision::Drop
    );
    assert_eq!(
        rules.decide(r"C:\a\b\keep.txt", "keep.txt", false, plain(), false),
        Decision::Keep
    );
}

#[test]
fn project_directories_are_conditional_on_a_sibling_manifest() {
    let dir = std::env::temp_dir().join(format!("discover-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("target")).expect("create temp dir");
    let path = dir.join("target");
    let path = path.to_string_lossy();

    {
        let rules = rules();
        assert_eq!(
            rules.decide(&path, "target", true, plain(), false),
            Decision::Keep
        );
    }

    std::fs::write(dir.join("Cargo.toml"), "").expect("write manifest");
    // A rescan builds fresh rules, so the cached sibling probe is refreshed
    let rules = rules();
    assert_eq!(
        rules.decide(&path, "target", true, plain(), false),
        Decision::Prune
    );

    std::fs::remove_dir_all(&dir).expect("remove temp dir");
}

#[test]
fn non_ascii_names_and_rules_fold_the_same_way() {
    let mut config = RulesConfig::default();
    config.exclude_names.push("ÄPFEL".to_owned());
    let rules = Rules::new(config).expect("rules build");
    assert_eq!(
        rules.decide(r"C:\work\äpfel", "äpfel", true, plain(), false),
        Decision::Drop
    );
}

#[test]
fn hidden_priority_directories_are_kept() {
    let rules = rules();
    let hidden = Attributes {
        hidden: true,
        system: true,
    };
    assert_eq!(
        rules.decide(
            r"C:\Users\me\Documents\.hidden",
            ".hidden",
            true,
            hidden,
            true
        ),
        Decision::Keep
    );
}

#[test]
fn settings_hash_is_stable_and_sensitive() {
    let baseline = rules_hash(&RulesConfig::default());
    assert_eq!(baseline, rules_hash(&RulesConfig::default()));

    let mut config = RulesConfig::default();
    config.exclude_names.push("custom.bin".to_owned());
    assert_ne!(baseline, rules_hash(&config));
}

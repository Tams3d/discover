use super::*;

fn tier_of(name: &str, query: &str) -> Tier {
    let lower = name.to_lowercase();
    let needle = query.to_lowercase();
    let hit = lower.find(&needle).expect("query matches the name");
    classify(lower.as_bytes(), name.as_bytes(), hit, needle.len())
}

#[test]
fn classifies_name_tiers() {
    assert_eq!(tier_of("Report", "report"), Tier::Exact);
    assert_eq!(tier_of("report.docx", "report"), Tier::ExactStem);
    assert_eq!(tier_of("report_final.xlsx", "report"), Tier::Prefix);
    assert_eq!(tier_of("annual report 2024.pdf", "report"), Tier::Word);
    assert_eq!(tier_of("annual reports.pdf", "report"), Tier::WordPrefix);
    assert_eq!(tier_of("bugreport.txt", "report"), Tier::Suffix);
    assert_eq!(tier_of("misreporting.log", "report"), Tier::Substring);
}

#[test]
fn camel_case_and_digits_are_word_boundaries() {
    // The hit starts at the uppercase R after a lowercase letter
    assert_eq!(tier_of("myReport.txt", "report"), Tier::Word);
    // A digit followed by a letter starts a word
    assert_eq!(tier_of("file2report", "report"), Tier::Word);
}

#[test]
fn boundary_helpers_handle_the_ends_of_a_name() {
    assert!(starts_word(b"report", 0));
    assert!(!starts_word(b"report", 6));
    assert!(ends_word(b"report", 0));
    assert!(ends_word(b"report", 6));
    assert!(ends_word(b"report", 7));
    assert!(!ends_word(b"report", 3));
    assert!(ends_word(b"report_final", 6));
    assert!(ends_word(b"myReport", 2));
}

#[test]
fn short_queries_gate_tiers() {
    assert!(!Tier::Substring.is_allowed(1));
    assert!(Tier::Prefix.is_allowed(1));
    assert!(Tier::WordPrefix.is_allowed(2));
    assert!(!Tier::Substring.is_allowed(2));
    assert!(Tier::Substring.is_allowed(3));
}

#[test]
fn lift_moves_one_tier_up_and_saturates() {
    assert_eq!(Tier::Substring.lift(), Tier::Suffix);
    assert_eq!(Tier::Exact.lift(), Tier::Exact);
}

#[test]
fn scores_order_by_tier_then_signals() {
    let plain = Features::default();
    assert!(score(Tier::Exact, Kind::File, &plain) > score(Tier::Prefix, Kind::File, &plain));
    assert!(score(Tier::Prefix, Kind::App, &plain) > score(Tier::Prefix, Kind::File, &plain));
    assert!(score(Tier::Prefix, Kind::Folder, &plain) > score(Tier::Prefix, Kind::File, &plain));

    // Frecency can cross one tier but is capped
    let launched = Features {
        launches: 100,
        recency_decay: 1.0,
        ..Features::default()
    };
    assert!(
        score(Tier::Prefix, Kind::File, &launched) > score(Tier::ExactStem, Kind::File, &plain)
    );
    let huge = Features {
        launches: 1_000_000,
        recency_decay: 1.0,
        ..Features::default()
    };
    let also_huge = Features {
        launches: 10_000_000,
        recency_decay: 1.0,
        ..Features::default()
    };
    assert_eq!(
        score(Tier::Prefix, Kind::File, &huge),
        score(Tier::Prefix, Kind::File, &also_huge)
    );
}

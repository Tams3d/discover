use super::*;

#[test]
fn lowercase_borrows_when_nothing_changes() {
    assert!(matches!(lowercase("report.txt"), Cow::Borrowed(_)));
}

#[test]
fn lowercase_handles_ascii_and_unicode() {
    assert_eq!(lowercase("Report.TXT"), "report.txt");
    assert_eq!(lowercase("ÄPFEL"), "äpfel");
}

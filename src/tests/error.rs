use super::*;

#[test]
fn shell_errors_read_like_sentences() {
    let err = AppError::shell(5, r"C:\work\report.txt");
    assert_eq!(
        err.to_string(),
        r"cannot open C:\work\report.txt: access was denied (shell code 5)"
    );

    // Unknown codes keep the number but stay readable
    let err = AppError::shell(99, "thing");
    assert_eq!(
        err.to_string(),
        "cannot open thing: the shell reported an error (shell code 99)"
    );
}

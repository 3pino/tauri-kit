use diag_log::redact_with_home;
use serde::Deserialize;

#[derive(Deserialize)]
struct FixtureFile {
    home_unix: String,
    home_windows: String,
    cases: Vec<FixtureCase>,
}

#[derive(Deserialize)]
struct FixtureCase {
    name: String,
    home: Option<String>,
    input: String,
    expected: String,
}

#[test]
fn shared_redact_fixtures_match_and_are_idempotent() {
    let raw = include_str!("redact_fixtures.json");
    let fixtures: FixtureFile = serde_json::from_str(raw).expect("valid fixture JSON");
    assert!(!fixtures.cases.is_empty());

    for case in &fixtures.cases {
        let home = match case.home.as_deref() {
            Some("unix") => Some(fixtures.home_unix.as_str()),
            Some("windows") => Some(fixtures.home_windows.as_str()),
            None => None,
            Some(other) => panic!("unknown home kind {other:?} in case {}", case.name),
        };

        let actual = redact_with_home(&case.input, home);
        assert_eq!(
            actual, case.expected,
            "redaction mismatch for case '{}'",
            case.name
        );

        let twice = redact_with_home(&actual, home);
        assert_eq!(
            twice, actual,
            "redaction is not idempotent for case '{}'",
            case.name
        );
    }
}

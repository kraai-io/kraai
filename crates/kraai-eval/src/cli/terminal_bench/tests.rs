use std::path::Path;

use super::format_summary;

#[test]
fn the_summary_says_when_attempts_were_discarded() {
    let summary = |discarded: serde_json::Value| {
        format_summary(
            &serde_json::json!({
                "tasks": {"one": {"passed": 1, "failed": 0, "errors": 1, "remaining": 0}},
                "leaks": [],
                "discarded": discarded,
            }),
            Path::new("results"),
        )
    };
    assert!(
        summary(serde_json::json!([]))
            == "Attempts: 1 passed, 0 failed, 1 errors, 0 remaining\nResults folder: results"
    );
    let discarded = serde_json::json!({"trial": "one__a", "task": "one", "reason": "provider"});
    assert!(summary(serde_json::json!([discarded.clone(), discarded])).contains(
        "\n2 attempts were discarded after provider or eval failures and run again; summary.json lists them\n"
    ));
}

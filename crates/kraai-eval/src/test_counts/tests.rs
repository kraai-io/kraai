use super::TestCounts;

#[test]
fn sums_every_libtest_summary() {
    let output = b"running 3 tests\n\
test a ... ok\n\
test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\
\n\
test result: ok. 4 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 1.50s\n";
    assert_eq!(
        TestCounts::from_libtest_output(output),
        Some(TestCounts {
            passed: 6,
            failed: 1
        })
    );
}

#[test]
fn output_without_a_summary_has_no_counts() {
    assert_eq!(
        TestCounts::from_libtest_output(b"error[E0425]: cannot find value `x`\n"),
        None
    );
}

#[test]
fn score_is_the_passed_share() {
    let counts = TestCounts {
        passed: 3,
        failed: 1,
    };
    assert_eq!(counts.score(), 0.75);
    assert_eq!(TestCounts::default().score(), 0.0);
}

#[test]
fn a_truncated_summary_discards_every_count() {
    let output = b"test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\
test result: FAILED. 1 passed;";
    assert_eq!(TestCounts::from_libtest_output(output), None);
}

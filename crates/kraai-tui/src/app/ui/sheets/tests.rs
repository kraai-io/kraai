use super::age;

#[test]
fn ages_use_the_largest_whole_unit() {
    for (seconds, expected) in [
        (0, " 0s"),
        (59, "59s"),
        (60, " 1m"),
        (3599, "59m"),
        (3600, " 1h"),
        (86399, "23h"),
        (86400, " 1d"),
        (86400 * 400, "400d"),
    ] {
        assert_eq!(age(seconds), expected);
    }
}

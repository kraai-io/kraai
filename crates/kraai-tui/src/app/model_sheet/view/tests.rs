use super::reach;

#[test]
fn a_ring_never_shows_more_rows_than_it_has() {
    for count in 1..40 {
        for limit in 0..8 {
            let (up, down) = reach(count, limit);
            assert!(up + down < count);
            assert!(up <= down && down <= up + 1);
            assert!(up + down + 1 == count || down == limit);
        }
    }
    assert_eq!(reach(0, 5), (0, 0));
}

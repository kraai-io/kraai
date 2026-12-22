use super::*;

#[test]
fn ids_created_in_the_same_millisecond_keep_their_order() {
    let ids: Vec<_> = std::iter::repeat_with(next_id).take(1_000).collect();
    assert!(
        ids.windows(2)
            .any(|pair| pair[0].timestamp_ms() == pair[1].timestamp_ms())
    );
    assert!(ids.is_sorted_by(|earlier, later| earlier < later));
}

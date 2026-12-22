use super::*;

#[test]
fn ids_created_in_the_same_millisecond_keep_their_order() {
    let time = SystemTime::now();
    let ids: Vec<_> = std::iter::repeat_with(|| next_id_at(time))
        .take(100)
        .collect();
    assert!(ids.is_sorted_by(|earlier, later| earlier < later));
}

#[test]
fn ids_keep_their_creation_order() {
    let ids: Vec<_> = std::iter::repeat_with(next_id).take(100).collect();
    assert!(ids.is_sorted_by(|earlier, later| earlier < later));
}

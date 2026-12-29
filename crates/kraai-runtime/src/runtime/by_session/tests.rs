use super::*;

#[test]
fn churn_prunes_dead_keys_without_replacing_live_values() {
    let sessions = BySession::<()>::default();
    let session = SessionId::new("active");
    let retained = sessions.get_or_create(&session);
    for n in 0..2000 {
        let id = SessionId::new(format!("temporary-{n}"));
        drop(sessions.get_or_create(&id));
        assert!(sessions.get(&id).is_none());
    }
    assert!(sessions.0.lock().unwrap().entries.len() <= 65);
    assert!(Arc::ptr_eq(&retained, &sessions.get_or_create(&session)));
}

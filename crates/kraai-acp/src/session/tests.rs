use super::*;

#[test]
fn a_session_being_deleted_refuses_prompts_until_the_deletion_fails() {
    let session = Arc::new(Session::new(Arc::default()));
    let active = session
        .begin_turn()
        .unwrap_or_else(|error| panic!("{error}"));
    let deletion = session.begin_deletion();
    assert!(active.token.is_cancelled());
    drop(active);
    assert!(session.begin_turn().is_err());

    let other = session.begin_deletion();
    drop(deletion);
    assert!(session.begin_turn().is_err());
    drop(other);
    let resumed = session.begin_turn().map(|turn| turn.token.is_cancelled());
    assert!(matches!(resumed, Ok(false)));
}

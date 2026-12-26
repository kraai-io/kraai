use super::{Interest, ObservedSessions};
use kraai_persistence::SessionObservation;
use kraai_types::SessionId;

#[test]
fn closing_a_session_keeps_a_change_that_was_not_reported_yet() {
    let observation = |revision| SessionObservation {
        revision,
        lease_active: true,
        lease_expired: false,
        lease_expires_at: 0,
        turn_timer: None,
    };
    let sessions = ObservedSessions::default();
    let session = SessionId::new("chat");
    sessions.open(session.clone(), observation(1), |_| false);
    sessions.close(session.clone(), observation(2));
    let watched = sessions.watched();
    let [(watched, observed)] = watched.as_slice() else {
        panic!("one session must be watched");
    };
    assert_eq!(watched, &session);
    assert_eq!(observed.interest, Interest::Listed(None));
    assert_eq!(observed.observation, observation(1));
}

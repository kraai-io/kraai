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

#[test]
fn reading_an_open_session_does_not_acknowledge_changes_for_other_subscribers() {
    let initial = SessionObservation {
        revision: 1,
        lease_active: true,
        lease_expired: false,
        lease_expires_at: 0,
        turn_timer: None,
    };
    let sessions = ObservedSessions::default();
    let session = SessionId::new("chat");
    sessions.open(session.clone(), initial.clone(), |_| false);
    let finished = SessionObservation {
        revision: 2,
        lease_active: false,
        ..initial.clone()
    };
    sessions.snapshot(&session, finished.clone());
    sessions.open(session, finished, |_| true);
    let watched = sessions.watched();
    let [(_, observed)] = watched.as_slice() else {
        panic!("one session must be watched");
    };
    assert_eq!(observed.interest, Interest::Open);
    assert_eq!(observed.observation, initial);
}

use super::*;
use kraai_types::{ModelId, ProviderId};

fn send() -> Request {
    Request::SendMessage {
        session_id: SessionId::new("test"),
        message: "prompt".into(),
        model_id: ModelId::new("model"),
        provider_id: ProviderId::new("provider"),
        options: Default::default(),
        queue: true,
    }
}

#[test]
fn last_rejected_request_releases_a_provisional_claim() {
    let events = RuntimeEventSender::new(1);
    let env = Environment::default();
    let first = events.reserve(&send(), 1, &env).unwrap().unwrap();
    let second = events.reserve(&send(), 1, &env).unwrap().unwrap();
    events.settle(first, false);
    assert!(events.reserve(&send(), 2, &env).is_err());
    events.settle(second, false);
    assert!(events.reserve(&send(), 2, &env).is_ok());
}

#[test]
fn late_rejections_cannot_release_a_successful_claim() {
    let events = RuntimeEventSender::new(1);
    let env = Environment::default();
    let first = events.reserve(&send(), 1, &env).unwrap().unwrap();
    let second = events.reserve(&send(), 1, &env).unwrap().unwrap();
    events.settle(second, true);
    events.settle(first, false);
    assert!(events.reserve(&send(), 2, &env).is_err());
    let session_id = SessionId::new("test");
    assert!(events.read_only(&session_id, Some(2)));
    let close = Request::CloseSession {
        session_id: session_id.clone(),
    };
    assert!(events.reserve(&close, 2, &env).unwrap().is_none());
    let close = events.reserve(&close, 1, &env).unwrap().unwrap();
    assert_eq!(events.settle(close, true).as_ref(), Some(&session_id));
    let change = Request::SetSessionProfile {
        session_id: session_id.clone(),
        profile_id: "other".into(),
    };
    let pending = events.reserve(&change, 1, &env).unwrap().unwrap();
    assert_eq!(events.release_closed(&session_id, || Some(())), None);
    assert!(events.reserve(&send(), 2, &env).is_err());
    assert_eq!(events.settle(pending, true).as_ref(), Some(&session_id));
    assert_eq!(events.release_closed(&session_id, || Some(())), Some(()));
    assert!(events.reserve(&send(), 2, &env).is_ok());
}

#[test]
fn close_cannot_release_a_session_once_disconnect_cleanup_has_started() {
    let events = RuntimeEventSender::new(1);
    let env = Environment::default();
    let session = SessionId::new("test");
    let claim = events.reserve(&send(), 1, &env).unwrap().unwrap();
    events.settle(claim, true);
    let close = Request::CloseSession {
        session_id: session.clone(),
    };
    let reservation = events.reserve(&close, 1, &env).unwrap().unwrap();
    events.settle(reservation, true);
    assert_eq!(events.begin_disconnect(1), std::slice::from_ref(&session));
    assert!(events.release_closed(&session, || Some(())).is_none());
    assert!(events.reserve(&send(), 2, &env).is_err());
    events.release_control(&session, 1);
    assert!(events.reserve(&send(), 2, &env).is_ok());
}

#[test]
fn compacting_takes_control_and_forking_does_not() {
    let events = RuntimeEventSender::new(1);
    let env = Environment::default();
    let session_id = SessionId::new("test");
    let compact = Request::CompactSession {
        session_id: session_id.clone(),
        selection: kraai_types::ModelSelection {
            provider_id: ProviderId::new("provider"),
            model_id: ModelId::new("model"),
            options: Default::default(),
        },
    };
    let fork = Request::ForkSession {
        session_id: session_id.clone(),
        workspace_dir: "/".into(),
    };
    let claim = events.reserve(&compact, 1, &env).unwrap().unwrap();
    assert!(events.reserve(&compact, 2, &env).is_err());
    assert!(events.reserve(&fork, 2, &env).unwrap().is_none());
    events.settle(claim, true);
    assert_eq!(events.begin_disconnect(1), [session_id]);
}

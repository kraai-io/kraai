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

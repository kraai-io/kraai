use super::*;
use crate::{FieldValueEntry, FieldViolation, ProviderSettings, RuntimeErrorKind, SettingsValue};

fn round_trip<T: Serialize + DeserializeOwned>(value: &T) -> T {
    serde_json::from_slice(&serde_json::to_vec(value).unwrap()).unwrap()
}

#[tokio::test]
async fn model_selection_and_structured_errors_survive_transport() {
    let selection = ModelSelection {
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new("model"),
        options: ModelOptionValues::from([
            (
                "mode".into(),
                kraai_types::ModelOptionValue::Choice("1".into()),
            ),
            (
                "enabled".into(),
                kraai_types::ModelOptionValue::Boolean(true),
            ),
            ("budget".into(), kraai_types::ModelOptionValue::Integer(512)),
        ]),
    };
    let session_id = SessionId::new("session");
    let (response, result) = oneshot::channel();
    let call = Command::SetSessionModel {
        session_id: session_id.clone(),
        selection: selection.clone(),
        response,
    }
    .into_call()
    .unwrap();
    assert!(call.cancel.is_none());
    let request = round_trip(&call.request);
    assert_eq!(request.session_id(), Some(&session_id));
    let (command, reply) = request.into_command(CancellationToken::new());
    let Command::SetSessionModel {
        selection: received,
        response,
        ..
    } = command
    else {
        panic!("expected model selection");
    };
    assert_eq!(received, selection);
    let error = RuntimeError::validation(vec![FieldViolation {
        field: "budget".into(),
        message: "out of range".into(),
    }]);
    response.send(Err(error.clone())).unwrap();
    (call.complete)(round_trip(&reply.await));
    assert_eq!(result.await.unwrap(), Err(error));
}

#[tokio::test]
async fn settings_reply_preserves_value_types() {
    let settings = SettingsDocument {
        providers: vec![ProviderSettings {
            id: "provider".into(),
            type_id: "mock".into(),
            values: vec![FieldValueEntry {
                key: "name".into(),
                value: SettingsValue::String("true".into()),
            }],
        }],
        models: Vec::new(),
    };
    let (response, result) = oneshot::channel();
    let call = Command::GetSettings { response }.into_call().unwrap();
    assert!(call.request.session_id().is_none());
    let (command, reply) = round_trip(&call.request).into_command(CancellationToken::new());
    let Command::GetSettings { response } = command else {
        panic!("expected settings request");
    };
    response.send(Ok(settings.clone())).unwrap();
    (call.complete)(round_trip(&reply.await));
    assert_eq!(result.await.unwrap(), Ok(settings));
}

#[tokio::test]
async fn send_message_keeps_cancellation_local_to_each_endpoint() {
    let client = CancellationToken::new();
    let server = CancellationToken::new();
    let (response, result) = oneshot::channel();
    let call = Command::SendMessage {
        session_id: SessionId::new("session"),
        message: "hello".into(),
        model_id: ModelId::new("model"),
        provider_id: ProviderId::new("provider"),
        options: ModelOptionValues::new(),
        queue: true,
        cancel: client.clone(),
        response,
    }
    .into_call()
    .unwrap();
    let (command, reply) = round_trip(&call.request).into_command(server.clone());
    let Command::SendMessage {
        cancel, response, ..
    } = command
    else {
        panic!("expected message");
    };
    client.cancel();
    assert!(call.cancel.unwrap().is_cancelled());
    assert!(!cancel.is_cancelled());
    server.cancel();
    assert!(cancel.is_cancelled());
    let outcome = SubmitMessageOutcome::Queued { position: 1 };
    response.send(Ok(outcome.clone())).unwrap();
    (call.complete)(round_trip(&reply.await));
    assert_eq!(result.await.unwrap(), Ok(outcome));
}

#[tokio::test]
async fn closed_and_malformed_replies_report_distinct_errors() {
    let (response, result) = oneshot::channel();
    let call = Command::ListModels { response }.into_call().unwrap();
    let (command, reply) = call.request.into_command(CancellationToken::new());
    drop(command);
    assert_eq!(reply.await, Err(RuntimeHandle::response_channel_closed()));
    (call.complete)(Ok(Value::Null));
    assert_eq!(
        result.await.unwrap().unwrap_err().kind,
        RuntimeErrorKind::Internal
    );
}

#[test]
fn lifecycle_commands_are_local() {
    assert!(Command::LoadConfig.into_call().is_none());
    assert!(Command::Shutdown { response: None }.into_call().is_none());
}

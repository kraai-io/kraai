use serde_json::json;

use super::Client;
use crate::support::{Harness, PROFILE_ID};

#[tokio::test]
async fn idle_observer_receives_another_clients_model_and_profile_changes() {
    let mut harness = Harness::new(Vec::new()).await;
    harness.install_profile().await;
    harness.initialize().await;
    let session = harness.session().await;
    let writer = Client::spawn(harness.root.path()).activate(&mut harness);
    harness.initialize().await;
    let loaded = harness.load_session(&session, 1).await;
    assert!(loaded.last().unwrap().get("result").is_some(), "{loaded:?}");

    let mut observer = writer.activate(&mut harness);
    for (id, key, value) in [
        (2, "model", "4:mock:mock-alternate"),
        (3, "profile", PROFILE_ID),
    ] {
        let saved = harness
            .request(
                id,
                "session/set_config_option",
                json!({"sessionId":session,"configId":key,"value":value}),
            )
            .await;
        let options = &saved.last().unwrap()["result"]["configOptions"];
        assert!(
            options
                .as_array()
                .unwrap()
                .iter()
                .any(|option| { option["id"] == key && option["currentValue"] == value }),
            "{saved:?}"
        );

        let writer = observer.activate(&mut harness);
        let messages = harness
            .until(|message| message["params"]["update"]["sessionUpdate"] == "config_option_update")
            .await;
        let params = &messages.last().unwrap()["params"];
        assert_eq!(params["sessionId"], session);
        assert_eq!(&params["update"]["configOptions"], options);
        observer = writer.activate(&mut harness);
    }

    harness.stop().await;
    observer.activate(&mut harness);
    harness.stop().await;
}

#[tokio::test]
async fn observer_tracks_implicit_model_changes_while_sender_remains_connected() {
    let mut harness = Harness::new(vec!["First".into(), "Second".into()]).await;
    harness.initialize().await;
    let session = harness.session().await;
    let id = kraai_types::SessionId::new(&session);
    let writer = super::runtime(&harness);
    let mut events = writer.subscribe_session(&id);
    for model in ["mock-model", "mock-alternate"] {
        writer
            .send_message(
                id.clone(),
                "prompt".into(),
                model.into(),
                "mock".into(),
                Default::default(),
            )
            .await
            .unwrap();
        kraai_test_support::hang_guard(async {
            while !matches!(
                events.recv().await.unwrap().event,
                kraai_runtime::Event::TurnCompleted { .. }
            ) {}
        })
        .await
        .unwrap();
    }
    harness
        .until(|message| {
            let update = &message["params"]["update"];
            update["sessionUpdate"] == "config_option_update"
                && update["configOptions"].as_array().is_some_and(|options| {
                    options.iter().any(|option| {
                        option["id"] == "model" && option["currentValue"] == "4:mock:mock-alternate"
                    })
                })
        })
        .await;
    writer.shutdown().await.unwrap();
    harness.stop().await;
}

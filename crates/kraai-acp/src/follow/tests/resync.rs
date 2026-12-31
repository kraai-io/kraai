use kraai_types::{AssistantPhase, MessageId, MessageStatus, ProviderId, StreamId};

use super::*;

const DISCARDED: &str = "The partial response was discarded; retrying the response.";

fn text(text: &str) -> AssistantItem {
    AssistantItem::Text {
        phase: AssistantPhase::FinalAnswer,
        text: text.into(),
    }
}

fn script() -> AssistantItem {
    AssistantItem::ScriptCall(kraai_types::ScriptCall {
        call_id: kraai_types::ToolCallId::new("call"),
        name: "kraai_nushell".into(),
        input: "ls".into(),
        arguments_error: None,
        rewrite: None,
    })
}

fn reasoning() -> AssistantItem {
    AssistantItem::Reasoning {
        provider_id: ProviderId::new("mock"),
        provider_type: "mock".into(),
        payload: Value::Null,
    }
}

fn streaming() -> MessageStatus {
    MessageStatus::Streaming {
        stream_id: StreamId::new("stream"),
    }
}

fn started(fixture: &Fixture, message_id: &str, text_value: &str) -> Event {
    Event::ItemStarted {
        session_id: fixture.id.clone(),
        message_id: message_id.into(),
        item_index: 0,
        item: text(text_value),
    }
}

fn transcript(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .filter_map(|message| {
            let update = message.pointer("/params/update")?;
            match update.get("sessionUpdate")?.as_str()? {
                "agent_message_chunk" => update.pointer("/content/text")?.as_str(),
                "tool_call" => update.get("title")?.as_str(),
                _ => None,
            }
        })
        .collect()
}

struct Resync<'a> {
    fixture: &'a Fixture,
    follower: Follower,
    snapshot: SessionSnapshot,
    tip: MessageId,
    before: usize,
}

impl<'a> Resync<'a> {
    async fn new(fixture: &'a Fixture) -> Self {
        let snapshot = fixture
            .runtime
            .get_session_snapshot(fixture.id.clone())
            .await
            .unwrap();
        let tip = MessageId::new(snapshot.session.tip_id.clone().unwrap());
        Self {
            fixture,
            follower: Follower::new(
                fixture.runtime.clone(),
                fixture.runtime.subscribe_session(&fixture.id),
                Renderer::new(fixture.id.clone(), fixture.connection(), 0),
                fixture.session.config_refresh.clone(),
                None,
            ),
            snapshot,
            tip,
            before: fixture.messages().len(),
        }
    }

    async fn sync(&mut self, items: &[AssistantItem], status: MessageStatus) {
        let mut snapshot = self.snapshot.clone();
        let message = snapshot.history.get_mut(&self.tip).unwrap();
        message.content = ConversationItem::Assistant {
            items: items.to_vec(),
        };
        message.status = status;
        self.follower
            .render
            .sync(&self.fixture.runtime, &mut snapshot, &mut Vec::new())
            .await
            .unwrap();
    }

    async fn event(&mut self, event: Event) {
        self.follower
            .event(RuntimeEvent {
                sequence: u64::MAX,
                event,
            })
            .await
            .unwrap();
    }

    async fn expect(self, expected: &[&str]) {
        let marker = format!("end-{}", self.before);
        self.follower
            .render
            .connection
            .send_notification(acp::SessionNotification::new(
                self.follower.render.id.clone(),
                acp::SessionUpdate::UserMessageChunk(acp::ContentChunk::new(content::text(
                    marker.clone(),
                ))),
            ))
            .unwrap();
        self.fixture
            .until_update("user_message_chunk", &marker)
            .await;
        let messages = self.fixture.messages();
        assert_eq!(transcript(&messages[self.before..]), expected);
    }
}

async fn finished(replies: Vec<Reply>, prompts: &[&str]) -> Fixture {
    let fixture = Fixture::new(replies).await;
    for prompt in prompts {
        fixture.send(&fixture.runtime, prompt).await;
        fixture.idle(&fixture.runtime).await;
    }
    fixture
}

#[tokio::test]
async fn observer_usage_stays_outside_completed_aborted_and_refused_prompts() {
    let release = Arc::new(Notify::new());
    let fixture = finished(
        vec![
            Reply::Text("reply"),
            Reply::Held("other", " tail", release.clone()),
        ],
        &["prompt"],
    )
    .await;
    let mut resync = Resync::new(&fixture).await;
    let model = crate::session::selected_model(&fixture.runtime, &fixture.id)
        .await
        .unwrap();
    let start = |task| start_prompt(&fixture.runtime, &model, task);
    let request = resync.snapshot.requests.get(&resync.tip).unwrap().clone();
    let usage = |input_tokens| Event::RequestUsageUpdated {
        session_id: fixture.id.clone(),
        request: Box::new(kraai_types::RequestUsage {
            usage: Some(kraai_types::TokenUsage {
                input_tokens,
                ..Default::default()
            }),
            ..request.clone()
        }),
    };

    let (prompt, mut response) = start(Task::Compact);
    resync.follower.start(prompt).await;
    resync.event(usage(10)).await;
    resync.follower.compacted(Ok(true)).await.unwrap();
    let reported = response.try_recv().unwrap().unwrap().usage.unwrap();
    assert_eq!(reported.input_tokens, 10);
    resync.event(usage(20)).await;
    assert!(resync.follower.render.usage.turn().is_none());

    let (prompt, mut response) = start(Task::Compact);
    resync.follower.start(prompt).await;
    resync.event(usage(25)).await;
    assert_eq!(resync.follower.render.usage.turn().unwrap().input_tokens, 5);
    resync.follower.fail(error::internal("interrupted")).await;
    assert!(response.try_recv().unwrap().is_err());
    resync.event(usage(30)).await;
    assert!(resync.follower.render.usage.turn().is_none());

    fixture.send(&fixture.runtime, "another client").await;
    let (prompt, mut response) = start(Task::Message("refused".into()));
    resync.follower.start(prompt).await;
    assert!(response.try_recv().unwrap().is_err());
    resync.event(usage(40)).await;
    assert!(resync.follower.render.usage.turn().is_none());
    release.notify_one();
    fixture.idle(&fixture.runtime).await;
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_events_release_streamed_text_without_replaying_it() {
    let fixture = finished(vec![Reply::Text("reply")], &["prompt"]).await;
    let session_id = fixture.id.clone();
    let mut snapshot = snapshot(&fixture.runtime, &session_id).await.unwrap();
    let message_id = snapshot.session.tip_id.unwrap();
    let message = snapshot
        .history
        .remove(&MessageId::new(&message_id))
        .unwrap();
    for (event, status) in [
        (
            Event::MessageUpserted {
                session_id: session_id.clone(),
                message: Box::new(message),
            },
            MessageStatus::Complete,
        ),
        (
            Event::TurnCompleted {
                session_id: session_id.clone(),
            },
            MessageStatus::Complete,
        ),
        (
            Event::StreamCancelled {
                session_id: session_id.clone(),
                message_id: message_id.clone(),
            },
            MessageStatus::Cancelled,
        ),
        (
            Event::StreamError {
                session_id,
                message_id: message_id.clone(),
                error: "disconnected".into(),
            },
            MessageStatus::Failed,
        ),
    ] {
        let mut resync = Resync::new(&fixture).await;
        resync.event(started(&fixture, &message_id, "reply")).await;
        assert!(resync.follower.render.buffered_text_capacity() >= "reply".len());
        resync.event(event).await;
        assert_eq!(resync.follower.render.buffered_text_capacity(), 0);
        resync.sync(&[text("reply")], status).await;
        resync.expect(&["reply"]).await;
    }
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_lag_recovery_keeps_the_prefix_until_history_fills_the_gap() {
    let fixture = finished(vec![Reply::Text("checking the file")], &["prompt"]).await;
    let mut resync = Resync::new(&fixture).await;
    let id = resync.tip.to_string();
    resync.event(started(&fixture, &id, "checking")).await;

    let (sender, events) = broadcast::channel(1);
    resync.follower.events = events.into();
    for delta in [" the", " file"] {
        sender
            .send(Arc::new(RuntimeEvent {
                sequence: u64::MAX,
                event: Event::ItemDelta {
                    session_id: fixture.id.clone(),
                    message_id: id.clone(),
                    item_index: 0,
                    delta: delta.into(),
                },
            }))
            .unwrap();
    }
    resync.follower.render.session_id = SessionId::new("missing-session");
    let error = resync.follower.drain().await.unwrap_err();
    resync.follower.fail(error).await;
    resync.follower.render.session_id = fixture.id.clone();
    resync.follower.drain().await.unwrap();

    resync
        .event(Event::MessageUpserted {
            session_id: fixture.id.clone(),
            message: Box::new(resync.snapshot.history.get(&resync.tip).unwrap().clone()),
        })
        .await;
    resync
        .event(Event::StreamComplete {
            session_id: fixture.id.clone(),
            message_id: id,
        })
        .await;
    resync
        .event(Event::TurnCompleted {
            session_id: fixture.id.clone(),
        })
        .await;
    resync.event(started(&fixture, "next", "later")).await;
    assert!(resync.follower.render.buffered_text_capacity() >= "checking".len());

    let items = [text("checking the file"), script()];
    resync.sync(&items, MessageStatus::Complete).await;
    assert_eq!(resync.follower.render.buffered_text_capacity(), 0);
    resync.sync(&items, MessageStatus::Complete).await;
    resync.event(started(&fixture, "next", "later")).await;
    resync
        .expect(&["checking", " the file", "Run Nushell script", "later"])
        .await;
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_image_replay_retries_the_image_without_losing_or_repeating_text() {
    let fixture = finished(
        vec![Reply::Text("earlier"), Reply::Text("checking the file")],
        &["own prompt"],
    )
    .await;
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(2, 3)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let bytes = bytes.into_inner();
    let image = fixture.runtime.import_image(bytes.clone()).await.unwrap();
    let path = fixture
        .root
        .path()
        .join("state/data/images")
        .join(&image.id);
    let content = MessageContent(vec![
        kraai_types::ContentPart::Text {
            text: "look here".into(),
        },
        kraai_types::ContentPart::Image { image },
    ]);
    fixture
        .runtime
        .send_content(
            fixture.id.clone(),
            content,
            "mock-model".into(),
            "mock".into(),
            Default::default(),
        )
        .await
        .unwrap();
    fixture.idle(&fixture.runtime).await;

    for prefix in [false, true] {
        let mut resync = Resync::new(&fixture).await;
        resync.follower.sent.push("own prompt".into());
        let id = resync.tip.to_string();
        if prefix {
            resync.event(started(&fixture, &id, "checking")).await;
        }
        tokio::fs::remove_file(&path).await.unwrap();
        let (sender, events) = broadcast::channel(1);
        resync.follower.events = events.into();
        for event in [
            started(&fixture, &id, "checking the"),
            Event::ItemDelta {
                session_id: fixture.id.clone(),
                message_id: id.clone(),
                item_index: 0,
                delta: " file".into(),
            },
        ] {
            sender
                .send(Arc::new(RuntimeEvent {
                    sequence: u64::MAX,
                    event,
                }))
                .unwrap();
        }
        let error = resync.follower.drain().await.unwrap_err();
        resync.follower.fail(error).await;
        resync.follower.drain().await.unwrap();
        resync
            .event(Event::StreamComplete {
                session_id: fixture.id.clone(),
                message_id: id,
            })
            .await;
        resync
            .event(Event::TurnCompleted {
                session_id: fixture.id.clone(),
            })
            .await;

        fixture.runtime.import_image(bytes.clone()).await.unwrap();
        resync.follower.sync().await.unwrap();
        resync.follower.sync().await.unwrap();
        let before = resync.before;
        if prefix {
            resync.expect(&["checking", "earlier", " the file"]).await;
        } else {
            resync.expect(&["earlier", "checking the file"]).await;
        }
        let messages = fixture.messages();
        let blocks = messages[before..]
            .iter()
            .filter_map(|message| message.pointer("/params/update"))
            .filter(|update| update["sessionUpdate"] == "user_message_chunk")
            .filter(|update| update.get("messageId").is_some())
            .map(|update| &update["content"])
            .collect::<Vec<_>>();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["text"], "look here");
        assert_eq!(blocks[1]["type"], "image");
    }
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_completed_stream_can_still_announce_a_missed_script() {
    let fixture = finished(vec![Reply::Text("reply")], &["prompt"]).await;
    let mut resync = Resync::new(&fixture).await;
    let id = resync.tip.to_string();
    let call = script();
    resync.event(started(&fixture, &id, "checking")).await;
    resync
        .event(Event::ItemStarted {
            session_id: fixture.id.clone(),
            message_id: id.clone(),
            item_index: 1,
            item: call.clone(),
        })
        .await;
    resync
        .event(Event::StreamComplete {
            session_id: fixture.id.clone(),
            message_id: id,
        })
        .await;
    assert_eq!(resync.follower.render.buffered_text_capacity(), 0);
    let items = [text("checking"), call];
    resync.sync(&items, MessageStatus::Complete).await;
    resync.sync(&items, MessageStatus::Complete).await;
    resync.expect(&["checking", "Run Nushell script"]).await;
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_removed_or_abandoned_stream_does_not_keep_its_prefix() {
    let fixture = finished(vec![Reply::Text("reply")], &["prompt"]).await;
    for removed in [true, false] {
        let mut resync = Resync::new(&fixture).await;
        resync.event(started(&fixture, "abandoned", "old")).await;
        if removed {
            resync
                .event(Event::MessagesRemoved {
                    session_id: fixture.id.clone(),
                    message_ids: vec![MessageId::new("abandoned")],
                })
                .await;
        } else {
            resync.sync(&[], streaming()).await;
        }
        assert_eq!(resync.follower.render.buffered_text_capacity(), 0);
        resync.event(started(&fixture, "abandoned", "new")).await;
        resync.expect(&["old", "new"]).await;
    }
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn resync_restarts_only_when_the_shown_text_was_replaced() {
    let fixture = finished(vec![Reply::Text("reply")], &["prompt"]).await;
    let cases: [(Vec<AssistantItem>, Vec<AssistantItem>, &[&str]); 11] = [
        (
            vec![text("old answer")],
            vec![text("a longer new answer")],
            &["old answer", DISCARDED, "a longer new answer"],
        ),
        (
            vec![text("old answer")],
            vec![text("old")],
            &["old answer", DISCARDED, "old"],
        ),
        (vec![text("old answer")], vec![], &["old answer", DISCARDED]),
        (
            vec![text("first"), text("second")],
            vec![text("first")],
            &["first", "\n\nsecond", DISCARDED, "first"],
        ),
        (
            vec![text("first"), text("second")],
            vec![text("other"), text("second more")],
            &["first", "\n\nsecond", DISCARDED, "other", "\n\nsecond more"],
        ),
        (
            vec![text("first"), text("second")],
            vec![text("first more"), text("second")],
            &["first", "\n\nsecond", DISCARDED, "first more", "\n\nsecond"],
        ),
        (
            vec![text("answer")],
            vec![reasoning(), text("answer")],
            &["answer", DISCARDED, "answer"],
        ),
        (
            vec![text("ab")],
            vec![text("日本")],
            &["ab", DISCARDED, "日本"],
        ),
        (vec![text("é")], vec![text("aé")], &["é", DISCARDED, "aé"]),
        (vec![text("日")], vec![text("日本")], &["日", "本"]),
        (
            vec![reasoning(), text("first")],
            vec![reasoning(), text("first more"), reasoning(), text("second")],
            &["first", " more", "\n\nsecond"],
        ),
    ];
    for (shown, stored, expected) in cases {
        let mut resync = Resync::new(&fixture).await;
        resync.sync(&shown, streaming()).await;
        resync.sync(&stored, streaming()).await;
        resync.sync(&stored, streaming()).await;
        resync.sync(&stored, MessageStatus::Complete).await;
        resync.expect(expected).await;
    }
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn text_after_an_emptied_response_follows_a_single_notice() {
    let fixture = finished(vec![Reply::Text("reply")], &["prompt"]).await;
    let mut resync = Resync::new(&fixture).await;
    for items in [
        vec![text("old")],
        vec![],
        vec![],
        vec![text("new")],
        vec![text("new text")],
    ] {
        resync.sync(&items, streaming()).await;
    }
    resync.expect(&["old", DISCARDED, "new", " text"]).await;
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn resync_after_a_live_restart_does_not_repeat_the_notice() {
    let fixture = finished(vec![Reply::Text("reply")], &["prompt"]).await;
    let mut resync = Resync::new(&fixture).await;
    let id = resync.tip.to_string();
    resync.event(started(&fixture, &id, "old")).await;
    resync
        .event(Event::StreamRestarted {
            session_id: fixture.id.clone(),
            message_id: id.clone(),
            reason: "connection reset".into(),
        })
        .await;
    resync.event(started(&fixture, &id, "fresh")).await;
    resync.sync(&[text("fresh text")], streaming()).await;
    resync
        .expect(&[
            "old",
            "connection reset; retrying the response.",
            "fresh",
            " text",
        ])
        .await;
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn resync_keeps_an_earlier_live_message_once() {
    let fixture = finished(
        vec![Reply::Text("first reply"), Reply::Text("last reply")],
        &["one", "two"],
    )
    .await;
    let mut resync = Resync::new(&fixture).await;
    let first = resync
        .snapshot
        .history
        .values()
        .find(|message| message.display_text() == "first reply")
        .unwrap()
        .id
        .to_string();
    let last = resync.tip.to_string();
    resync.event(started(&fixture, &first, "first reply")).await;
    resync.event(started(&fixture, &last, "last")).await;
    resync
        .sync(&[text("last reply")], MessageStatus::Complete)
        .await;
    resync.expect(&["first reply", "last", " reply"]).await;
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_updates_render_a_reissued_response_separately() {
    let dropped = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let fixture = Fixture::new(vec![
        Reply::Dropped("abandoned", dropped.clone()),
        Reply::Held("replacement answer", " tail", release.clone()),
    ])
    .await;
    let mut actual = fixture.runtime.subscribe_session(&fixture.id);
    let (updates, events) = broadcast::channel(8);
    fixture.follow_with(events.into());
    let refresh = || {
        updates
            .send(Arc::new(RuntimeEvent {
                sequence: u64::MAX,
                event: Event::HistoryUpdated {
                    session_id: fixture.id.clone(),
                },
            }))
            .unwrap()
    };
    let mut item = async |expected: &str| {
        kraai_test_support::hang_guard(async {
            loop {
                if let Event::ItemStarted {
                    item: AssistantItem::Text { text, .. },
                    ..
                } = actual.recv().await.unwrap().event
                    && text == expected
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
    };
    fixture.send(&fixture.runtime, "other").await;
    item("abandoned").await;
    refresh();
    fixture
        .until_update("agent_message_chunk", "abandoned")
        .await;
    dropped.notify_one();
    item("replacement answer").await;
    refresh();
    refresh();
    fixture
        .until_update("agent_message_chunk", "replacement answer")
        .await;
    release.notify_one();
    fixture.idle(&fixture.runtime).await;
    refresh();
    fixture.until_update("agent_message_chunk", " tail").await;
    assert_eq!(
        transcript(&fixture.messages()),
        ["abandoned", DISCARDED, "replacement answer", " tail"]
    );
    fixture.runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn resync_reads_past_the_snapshot_without_echoing_our_prompt() {
    let fixture = Fixture::new(vec![Reply::Text("first reply"), Reply::Text("last reply")]).await;
    for prompt in ["other prompt", "own prompt"] {
        fixture.send(&fixture.runtime, prompt).await;
        fixture.idle(&fixture.runtime).await;
    }
    let mut snapshot = fixture
        .runtime
        .get_session_snapshot(fixture.id.clone())
        .await
        .unwrap();
    let stream = snapshot.session.tip_id.clone().unwrap();
    let tip = kraai_types::MessageId::new(&stream);
    snapshot.older_history = snapshot.history.get(&tip).unwrap().parent_id.clone();
    snapshot.history.retain(|id, _| id == &tip);

    let mut render = Renderer::new(fixture.id.clone(), fixture.connection(), 0);
    let mut own = vec!["own prompt".into()];
    render
        .sync(&fixture.runtime, &mut snapshot, &mut own)
        .await
        .unwrap();
    assert!(own.is_empty());
    fixture
        .until_update("agent_message_chunk", "last reply")
        .await;
    let messages = fixture.messages();
    let chunks = messages
        .iter()
        .filter_map(|message| message.pointer("/params/update/content/text")?.as_str())
        .collect::<Vec<_>>();
    assert_eq!(chunks, ["other prompt", "first reply", "last reply"]);
    fixture.runtime.shutdown().await.unwrap();
}

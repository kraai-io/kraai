use kraai_runtime::SessionSnapshot;
use kraai_types::{AssistantPhase, MessageId, MessageStatus, ProviderId, StreamId};

use super::*;

const DISCARDED: &str = "The partial response was discarded; retrying the response.";

fn text(text: &str) -> AssistantItem {
    AssistantItem::Text {
        phase: AssistantPhase::FinalAnswer,
        text: text.into(),
    }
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
    render: Renderer,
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
            render: Renderer::new(fixture.id.clone(), fixture.connection(), 0),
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
        self.render
            .sync(&self.fixture.runtime, &mut snapshot, &mut Vec::new())
            .await
            .unwrap();
    }

    async fn event(&mut self, event: Event) {
        self.render
            .event(&self.fixture.runtime, event)
            .await
            .unwrap();
    }

    async fn expect(self, expected: &[&str]) {
        let marker = format!("end-{}", self.before);
        self.render
            .connection
            .send_notification(acp::SessionNotification::new(
                self.render.id.clone(),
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

use super::*;
use tokio::fs;

fn file_entry(
    path: &Path,
    opened_event: &str,
    state: ContextEntryState,
    text: &str,
) -> ContextEntry {
    ContextEntry {
        id: None,
        anchor: Some(MessageId::new("message")),
        source: ContextSource::File {
            path: path.to_path_buf(),
            opened_event: opened_event.into(),
        },
        state,
        text: text.into(),
        changes: 0,
        changed_at: 0,
        added: false,
    }
}

fn refresh(entries: Vec<ContextEntry>, removals: Vec<ContextStateMutation>) -> ContextRefresh {
    ContextRefresh {
        entries,
        mutations: removals,
        ..ContextRefresh::default()
    }
}

async fn generation(store: &SqliteContextStateStore, session: &SessionId) -> u64 {
    store.load(session).await.unwrap().generation
}

async fn save(
    store: &SqliteContextStateStore,
    session: &SessionId,
    refresh: ContextRefresh,
) -> Option<SavedRefresh> {
    let generation = generation(store, session).await;
    store
        .save_refresh(session, generation, refresh, &HashSet::new())
        .await
        .unwrap()
}

async fn stored_json(database: &Database) -> String {
    database
        .read(|connection, _| {
            Ok(connection
                .query_row(
                    "SELECT group_concat(data) FROM (SELECT data FROM records WHERE kind = 'context'
                     UNION ALL SELECT text FROM context_texts)",
                    [],
                    |row| row.get::<_, Option<String>>(0),
                )?
                .unwrap_or_default())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn closing_keeps_entries_until_a_refresh_drops_them_and_dropping_erases_them() {
    for source in ["command", "runtime", "refresh"] {
        let root = std::env::temp_dir().join(format!("file-context-close-{}", Ulid::generate()));
        fs::create_dir(&root).await.unwrap();
        let session = SessionId::new("session");
        let store = SqliteContextStateStore::new(&root);
        let closed = root.join("closed.txt");
        let retained = root.join("retained.txt");
        let event = store
            .append_runtime(
                &session,
                "test",
                vec![
                    ContextStateMutation::OpenFile {
                        path: closed.clone(),
                        scope: OpenFileScope::Host,
                    },
                    ContextStateMutation::OpenFile {
                        path: retained.clone(),
                        scope: OpenFileScope::Host,
                    },
                ],
            )
            .await
            .unwrap()
            .unwrap();
        let entries = vec![
            file_entry(
                &closed,
                &event.id,
                ContextEntryState::Current,
                "closed-file-sensitive-contents",
            ),
            file_entry(
                &retained,
                &event.id,
                ContextEntryState::Current,
                "retained-file-contents",
            ),
        ];
        let entries = save(&store, &session, refresh(entries, vec![]))
            .await
            .unwrap()
            .entries;
        let before = generation(&store, &session).await;
        let mutations = vec![ContextStateMutation::CloseFile {
            path: closed.clone(),
            reason: None,
        }];
        match source {
            "command" => {
                store
                    .append_command(
                        &session,
                        &ScriptExecutionId::new("execution"),
                        0,
                        &CommandInvocationId::new("invocation"),
                        "kraai-close-files",
                        mutations,
                    )
                    .await
                    .unwrap();
            }
            "runtime" => {
                store
                    .append_runtime(&session, "test", mutations)
                    .await
                    .unwrap();
            }
            _ => {
                save(&store, &session, refresh(entries.clone(), mutations))
                    .await
                    .unwrap();
            }
        }
        let restarted = SqliteContextStateStore::new(&root);
        let saved = restarted.load(&session).await.unwrap();
        assert!(saved.entries == entries);
        assert!(
            saved
                .open_files()
                .iter()
                .map(|file| &file.path)
                .eq([&retained])
        );
        assert!(saved.generation > before);
        assert!(
            store
                .save_refresh(
                    &session,
                    before,
                    refresh(entries.clone(), vec![]),
                    &HashSet::new()
                )
                .await
                .unwrap()
                .is_none()
        );
        let cleaned = entries.get(1..).unwrap_or_default().to_vec();
        store
            .save_refresh(
                &session,
                saved.generation,
                refresh(cleaned.clone(), vec![]),
                &HashSet::new(),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(store.load(&session).await.unwrap().entries == cleaned);
        let json = stored_json(&store.database).await;
        assert!(json.contains("retained-file-contents"));
        assert!(!json.contains("closed-file-sensitive-contents"));
        fs::remove_dir_all(root).await.unwrap();
    }
}

#[tokio::test]
async fn refresh_commit_checks_the_generation_and_atomically_applies_removals() {
    let root = std::env::temp_dir().join(format!("file-context-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let session = SessionId::new("session");
    let store = SqliteContextStateStore::new(&root);
    let path = root.join("file.txt");
    let event = store
        .append_runtime(
            &session,
            "test",
            vec![ContextStateMutation::OpenFile {
                path: path.clone(),
                scope: OpenFileScope::Host,
            }],
        )
        .await
        .unwrap()
        .unwrap();
    let entry = file_entry(&path, &event.id, ContextEntryState::Current, "original\r\n");
    let stored = save(&store, &session, refresh(vec![entry], vec![]))
        .await
        .unwrap();
    let entry = stored.entries.first().cloned().unwrap();
    let reopened = SqliteContextStateStore::new(&root);
    assert!(reopened.load(&session).await.unwrap().entries == vec![entry.clone()]);
    store
        .append_runtime(
            &session,
            "test",
            vec![ContextStateMutation::OpenFile {
                path: path.clone(),
                scope: OpenFileScope::Host,
            }],
        )
        .await
        .unwrap();
    let removals = vec![ContextStateMutation::CloseFile {
        path,
        reason: Some("missing".into()),
    }];
    assert!(
        store
            .save_refresh(
                &session,
                stored.generation,
                refresh(vec![], removals.clone()),
                &HashSet::new()
            )
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.load(&session).await.unwrap().entries == vec![entry.clone()]);
    assert!(store.list(&session).await.unwrap().len() == 1);
    save(&store, &session, refresh(vec![], removals))
        .await
        .unwrap();
    let document = store.load(&session).await.unwrap();
    assert!(document.entries.is_empty() && document.open_files().is_empty());
    assert!(document.events.is_empty());
    store.delete(&session).await.unwrap();
    assert!(store.list(&session).await.unwrap().is_empty());
    assert!(store.load(&session).await.unwrap().entries.is_empty());
    fs::remove_dir_all(root).await.unwrap();
}

fn layout(latest: &str, item: u64) -> RequestLayout {
    RequestLayout {
        latest: MessageId::new(latest),
        items: vec![item],
        estimated_tokens: 10,
        observed: false,
        sent_at: None,
    }
}

#[test]
fn cache_entries_expire_only_after_a_reported_lifetime() {
    let sent = RequestLayout {
        sent_at: Some(1_000),
        ..layout("sent", 1)
    };
    let mut observation = CacheObservation::default();
    observation.record(&sent, &kraai_types::TokenUsage::default());
    assert!(!observation.expired(&sent, u64::MAX));
    observation.record(
        &sent,
        &kraai_types::TokenUsage {
            cache_lifetime_secs: Some(300),
            ..kraai_types::TokenUsage::default()
        },
    );
    observation.record(&sent, &kraai_types::TokenUsage::default());
    assert!(!observation.expired(&sent, 0));
    assert!(!observation.expired(&sent, 1_300));
    assert!(observation.expired(&sent, 1_301));
    assert!(!observation.expired(&layout("undated", 1), u64::MAX));
}

fn model_layout(model: &str, latest: &str, item: u64) -> ModelLayout {
    ModelLayout {
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new(model),
        layout: layout(latest, item),
    }
}

fn reply_usage(model: &str, latest: &str, item: u64, usage: kraai_types::TokenUsage) -> ReplyUsage {
    ReplyUsage {
        layout: model_layout(model, latest, item),
        reply: MessageId::new(format!("{latest}-reply")),
        usage,
    }
}

fn prompt(input: usize, cache_read: usize, cache_write: usize) -> kraai_types::TokenUsage {
    kraai_types::TokenUsage {
        input_tokens: input,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        ..kraai_types::TokenUsage::default()
    }
}

async fn stored_layouts(database: &Database) -> String {
    database
        .read(|connection, _| {
            Ok(connection
                .query_row(
                    "SELECT group_concat(data) FROM records
                     WHERE kind IN ('context_layouts', 'cache_observation')",
                    [],
                    |row| row.get::<_, Option<String>>(0),
                )?
                .unwrap_or_default())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn sent_layouts_are_recorded_per_model_while_their_context_is_unchanged() {
    let root = std::env::temp_dir().join(format!("context-layouts-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let session = SessionId::new("session");
    let store = SqliteContextStateStore::new(&root);
    let (provider, first, second) = (
        ProviderId::new("provider"),
        ModelId::new("first"),
        ModelId::new("second"),
    );
    let one = save(&store, &session, ContextRefresh::default())
        .await
        .unwrap()
        .generation;
    assert!(store.load(&session).await.unwrap().layouts.0.is_empty());
    let unchanged = stored_layouts(&store.database).await;
    assert!(
        !store
            .record_sent(
                &session,
                one.saturating_add(1),
                model_layout("first", "one", 1)
            )
            .await
            .unwrap()
    );
    assert_eq!(stored_layouts(&store.database).await, unchanged);
    for (model, item) in [("first", 1), ("second", 2)] {
        assert!(
            store
                .record_sent(&session, one, model_layout(model, "one", item))
                .await
                .unwrap()
        );
    }
    let compacted = vec![file_entry(
        Path::new("a"),
        "e",
        ContextEntryState::Current,
        "current",
    )];
    let two = store
        .save_compacted(&session, one, compacted.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(two > one);
    let unchanged = stored_json(&store.database).await;
    assert!(
        store
            .save_compacted(&session, one, vec![])
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(stored_json(&store.database).await, unchanged);
    assert!(
        store
            .record_sent(&session, two, model_layout("first", "two", 3))
            .await
            .unwrap()
    );
    let restarted = SqliteContextStateStore::new(&root)
        .load(&session)
        .await
        .unwrap();
    assert!(
        restarted
            .entries
            .iter()
            .map(|entry| entry.text.as_str())
            .eq(["current"])
    );
    assert_eq!(
        restarted.layouts(&provider, &first).unwrap().submitted,
        Some(layout("two", 3))
    );
    assert_eq!(
        restarted.layouts(&provider, &second).unwrap().submitted,
        Some(layout("one", 2))
    );
    fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn a_reply_is_recorded_once_and_merged_into_the_latest_observation() {
    let root = std::env::temp_dir().join(format!("cache-observations-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let store = SqliteContextStateStore::new(&root);
    let provider = ProviderId::new("provider");
    let model = ModelId::new("model");
    let (one, two) = (SessionId::new("one"), SessionId::new("two"));
    for (session, item) in [(&one, 1), (&two, 2)] {
        let generation = generation(&store, session).await;
        assert!(
            store
                .record_sent(session, generation, model_layout("model", "sent", item))
                .await
                .unwrap()
        );
    }
    let written = reply_usage("model", "sent", 1, prompt(10, 0, 10));
    let id = layout::observation_id(&provider, &model).unwrap();
    let unreadable = id.clone();
    store
        .database
        .transaction(move |transaction, _| {
            transaction.execute(
                "INSERT INTO records(kind, id, data) VALUES ('cache_observation', ?1, '{')",
                [unreadable],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(store.record_reply(&one, &written).await.is_err());
    let layouts = store.load(&one).await.unwrap();
    let layouts = layouts.layouts(&provider, &model).unwrap();
    assert!(
        layouts
            .submitted
            .as_ref()
            .is_some_and(|layout| !layout.observed)
    );
    assert!(layouts.measured.is_none());
    store
        .database
        .transaction(move |transaction, _| {
            transaction.execute(
                "DELETE FROM records WHERE kind = 'cache_observation' AND id = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let first = store.record_reply(&one, &written).await.unwrap().unwrap();
    assert_eq!(
        first,
        CacheObservation {
            writes: true,
            tokens_permille: Some(2_000),
            lifetime_secs: None,
        }
    );
    assert_eq!(
        store.record_reply(&one, &written).await.unwrap(),
        Some(first)
    );
    let layouts = store.load(&one).await.unwrap();
    let layouts = layouts.layouts(&provider, &model).unwrap();
    assert!(
        layouts
            .submitted
            .as_ref()
            .is_some_and(|layout| layout.observed)
    );
    assert_eq!(
        layouts.measured,
        Some(MeasuredReply {
            reply: MessageId::new("sent-reply"),
            estimated_tokens: 10,
        })
    );

    let other_session = SqliteContextStateStore::new(&root);
    let stale = reply_usage("model", "sent", 2, prompt(10, 0, 0));
    let merged = other_session
        .record_reply(&two, &stale)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        merged,
        CacheObservation {
            writes: true,
            tokens_permille: Some(1_500),
            lifetime_secs: None,
        }
    );
    assert_eq!(
        store
            .record_reply(&two, &reply_usage("model", "other", 2, prompt(90, 0, 0)))
            .await
            .unwrap(),
        Some(merged.clone())
    );
    assert_eq!(
        store.cache_observation(&provider, &model).await.unwrap(),
        Some(merged)
    );
    assert!(
        store
            .cache_observation(&provider, &ModelId::new("model/b"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .cache_observation(&ProviderId::new("other"), &model)
            .await
            .unwrap()
            .is_none()
    );
    let legacy = layout::observation_id(&provider, &ModelId::new("model/c")).unwrap();
    store
        .database
        .transaction(move |transaction, _| {
            write_record(
                transaction,
                "cache_observation",
                &legacy,
                None,
                &serde_json::json!({"reads": 0, "misses": 9, "hit_permille": 0, "writes": false}),
            )
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .cache_observation(&provider, &ModelId::new("model/c"))
            .await
            .unwrap(),
        Some(CacheObservation::default())
    );
    fs::remove_dir_all(root).await.unwrap();
}

fn event(id: &str, message: Option<&str>, mutation: ContextStateMutation) -> ContextStateEvent {
    ContextStateEvent {
        id: id.into(),
        source: ContextStateEventSource::Runtime {
            component: "test".into(),
        },
        mutations: vec![mutation],
        message_id: message.map(MessageId::new),
    }
}

fn open_file(path: &str, scope: OpenFileScope) -> ContextStateMutation {
    ContextStateMutation::OpenFile {
        path: path.into(),
        scope,
    }
}

fn close_file(path: &str) -> ContextStateMutation {
    ContextStateMutation::CloseFile {
        path: path.into(),
        reason: None,
    }
}

fn opened(document: &StoredDocument) -> Vec<(String, OpenFileScope, String)> {
    open_files(&document.opened, &document.events)
        .into_iter()
        .map(|file| {
            (
                file.path.display().to_string(),
                file.scope,
                file.opened_event,
            )
        })
        .collect()
}

#[test]
fn open_files_keep_their_first_event_take_the_latest_scope_and_close_in_order() {
    let mut document = StoredDocument::default();
    let workspace = OpenFileScope::Workspace {
        root: PathBuf::from("/workspace"),
    };
    document.push_event(event("e1", None, open_file("a", workspace)));
    document.push_event(event("e2", None, open_file("a", OpenFileScope::Host)));
    document.push_event(event("e3", None, open_file("b", OpenFileScope::Host)));
    assert_eq!(
        opened(&document),
        vec![
            ("a".into(), OpenFileScope::Host, "e1".into()),
            ("b".into(), OpenFileScope::Host, "e3".into()),
        ]
    );
    document.push_event(event("e4", None, close_file("a")));
    assert_eq!(
        opened(&document),
        vec![("b".into(), OpenFileScope::Host, "e3".into())]
    );
}

#[test]
fn folding_keeps_the_state_and_the_revertible_tail() {
    let mut document = StoredDocument::default();
    document.push_event(event(
        "e1",
        Some("old"),
        open_file("a", OpenFileScope::Host),
    ));
    document.push_event(event(
        "e2",
        Some("recent"),
        open_file("b", OpenFileScope::Host),
    ));
    document.push_event(event("e3", None, close_file("a")));
    document.push_event(event("e4", Some("recent"), close_file("b")));
    let state = opened(&document);
    let recent = HashSet::from([MessageId::new("recent")]);
    assert!(document.fold(&recent));
    assert!(!document.fold(&recent));
    assert_eq!(opened(&document), state);
    assert_eq!(
        document
            .events
            .iter()
            .map(|event| event.id.as_str())
            .collect::<Vec<_>>(),
        ["e2", "e3", "e4"]
    );
    assert!(document.fold(&HashSet::new()));
    assert!(document.events.is_empty());
    assert_eq!(opened(&document), state);
}

#[test]
fn reverting_messages_restores_earlier_open_files_and_drops_entries_from_the_reverted_turn() {
    let mut document = StoredDocument::default();
    document.push_event(event(
        "e1",
        Some("first"),
        open_file("a", OpenFileScope::Host),
    ));
    document.push_event(event("e2", Some("second"), close_file("a")));
    document.push_event(event(
        "e3",
        Some("second"),
        open_file("b", OpenFileScope::Host),
    ));
    let entry = |id: u64, path: &str, opened: &str, anchor: Option<&str>| {
        StoredEntry::new(
            id,
            &ContextEntry {
                anchor: anchor.map(MessageId::new),
                ..file_entry(Path::new(path), opened, ContextEntryState::Current, path)
            },
        )
    };
    let instruction = StoredEntry::new(
        0,
        &ContextEntry {
            id: None,
            anchor: None,
            source: ContextSource::Instruction {
                key: "agents".into(),
                label: "AGENTS.md".into(),
            },
            state: ContextEntryState::Current,
            text: "rules".into(),
            changes: 0,
            changed_at: 0,
            added: false,
        },
    );
    document.entries = vec![
        instruction,
        entry(1, "a", "e1", Some("first")),
        entry(2, "a", "e1", Some("second")),
        entry(3, "b", "e3", Some("first")),
    ];
    assert!(
        document
            .revert(&HashSet::from([MessageId::new("other")]))
            .is_none()
    );
    assert_eq!(
        document.revert(&HashSet::from([MessageId::new("second")])),
        Some(vec![2, 3])
    );
    assert_eq!(
        opened(&document),
        vec![("a".into(), OpenFileScope::Host, "e1".into())]
    );
    assert!(document.entries.iter().map(|entry| entry.id).eq([0, 1]));
}

#[test]
fn reverting_messages_drops_folded_open_files_they_opened() {
    let mut document = StoredDocument::default();
    document.push_event(event(
        "e1",
        Some("first"),
        open_file("a", OpenFileScope::Host),
    ));
    document.push_event(event("e2", None, open_file("b", OpenFileScope::Host)));
    document.push_event(event(
        "e3",
        Some("second"),
        open_file("c", OpenFileScope::Host),
    ));
    assert!(document.fold(&HashSet::new()));
    assert!(document.events.is_empty());
    assert!(
        document
            .revert(&HashSet::from([MessageId::new("second")]))
            .is_some()
    );
    assert_eq!(
        opened(&document),
        vec![
            ("a".into(), OpenFileScope::Host, "e1".into()),
            ("b".into(), OpenFileScope::Host, "e2".into()),
        ]
    );
    assert!(
        document
            .revert(&HashSet::from([MessageId::new("first")]))
            .is_some()
    );
    assert_eq!(
        opened(&document),
        vec![("b".into(), OpenFileScope::Host, "e2".into())]
    );
    assert!(
        document
            .revert(&HashSet::from([MessageId::new("first")]))
            .is_none()
    );
}

mod migration;
mod ownership;
mod prepared;
mod texts;

#[tokio::test]
async fn edits_track_what_the_model_knows_of_open_files_only() {
    let root = std::env::temp_dir().join(format!("file-context-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let session = SessionId::new("session");
    let store = SqliteContextStateStore::new(&root);
    let path = root.join("open.txt");
    let known = || async {
        let document = store.load(&session).await.unwrap();
        document.open_files().first().unwrap().known.clone()
    };
    let mut sequence = 0;
    let mut command = |mutation| {
        sequence += 1;
        let store = &store;
        let session = &session;
        async move {
            store
                .append_command(
                    session,
                    &ScriptExecutionId::new("execution"),
                    sequence,
                    &CommandInvocationId::new(format!("invocation-{sequence}")),
                    "kraai-edit-file",
                    vec![mutation],
                )
                .await
                .unwrap()
        }
    };
    let edit = |previous: Option<&str>, digest: &str| ContextStateMutation::EditFile {
        path: path.clone(),
        previous: previous.map(String::from),
        digest: digest.into(),
    };
    for mutation in [
        ContextStateMutation::OpenFile {
            path: path.clone(),
            scope: OpenFileScope::Host,
        },
        ContextStateMutation::ShowFile {
            path: path.clone(),
            digest: Some("d1".into()),
        },
    ] {
        store
            .append_runtime(&session, "test", vec![mutation])
            .await
            .unwrap();
    }
    assert_eq!(known().await.as_deref(), Some("d1"));
    command(edit(Some("d1"), "d2")).await;
    assert_eq!(known().await.as_deref(), Some("d2"));
    command(edit(Some("d1"), "d3")).await;
    assert_eq!(known().await, None);
    command(edit(None, "d4")).await;
    assert_eq!(known().await.as_deref(), Some("d4"));
    command(ContextStateMutation::FailEdit { path: path.clone() }).await;
    assert_eq!(known().await, None);

    let events = store.list(&session).await.unwrap().len();
    let elsewhere = ContextStateMutation::EditFile {
        path: root.join("closed.txt"),
        previous: None,
        digest: "d5".into(),
    };
    assert!(command(elsewhere).await.is_none());
    assert_eq!(store.list(&session).await.unwrap().len(), events);
    fs::remove_dir_all(root).await.unwrap();
}

fn dropped(message: &str, digest: &str) -> DroppedRead {
    DroppedRead {
        message: MessageId::new(message),
        stdout_digest: digest.into(),
        lines: vec![DroppedLines {
            start: 1,
            len: 4,
            pointer: String::from("[a.rs lines 1-4]"),
        }],
    }
}

#[tokio::test]
async fn dropped_reads_accumulate_until_their_message_is_reverted_or_the_context_deleted() {
    let root = std::env::temp_dir().join(format!("file-context-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let session = SessionId::new("session");
    let store = SqliteContextStateStore::new(&root);
    let with_drops = |drops: Vec<DroppedRead>| ContextRefresh {
        dropped: drops,
        ..ContextRefresh::default()
    };
    save(&store, &session, with_drops(vec![dropped("first", "a")]))
        .await
        .unwrap();
    save(
        &store,
        &session,
        with_drops(vec![dropped("second", "b"), dropped("first", "c")]),
    )
    .await
    .unwrap();
    assert_eq!(
        store.load(&session).await.unwrap().dropped,
        [
            dropped("first", "a"),
            dropped("second", "b"),
            dropped("first", "c")
        ]
    );

    store
        .revert_messages(&session, &[MessageId::new("first")])
        .await
        .unwrap();
    assert_eq!(
        store.load(&session).await.unwrap().dropped,
        [dropped("second", "b")]
    );
    store.delete(&session).await.unwrap();
    assert!(store.load(&session).await.unwrap().dropped.is_empty());
    fs::remove_dir_all(root).await.unwrap();
}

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
        removals,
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

async fn stored_json(root: &Path) -> String {
    let database = Database::new(root);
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
        let json = stored_json(&root).await;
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
    save(&store, &session, refresh(vec![], removals.clone()))
        .await
        .unwrap();
    assert!(store.load(&session).await.unwrap().entries.is_empty());
    let events = store.list(&session).await.unwrap();
    assert!(
        events
            .last()
            .is_some_and(|event| event.mutations == removals)
    );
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
        generation: 0,
    }
}

fn model_layout(model: &str, latest: &str, item: u64) -> ModelLayout {
    ModelLayout {
        provider_id: ProviderId::new("provider"),
        model_id: ModelId::new(model),
        layout: layout(latest, item),
    }
}

#[tokio::test]
async fn layouts_count_as_sent_only_once_their_request_starts_and_stay_per_model() {
    let root = std::env::temp_dir().join(format!("context-layouts-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let session = SessionId::new("session");
    let store = SqliteContextStateStore::new(&root);
    let (provider, first, second) = (
        ProviderId::new("provider"),
        ModelId::new("first"),
        ModelId::new("second"),
    );
    let save_layout = |pending: ModelLayout, observed: Option<ModelLayout>| {
        let store = &store;
        let session = &session;
        async move {
            let refresh = ContextRefresh {
                pending: Some(pending),
                observed,
                ..ContextRefresh::default()
            };
            save(store, session, refresh).await.unwrap().generation
        }
    };
    let at = |latest: &str, item: u64, generation: u64| RequestLayout {
        generation,
        ..layout(latest, item)
    };
    let one = save_layout(model_layout("first", "one", 1), None).await;
    let loaded = store.load(&session).await.unwrap();
    let layouts = loaded.layouts(&provider, &first).unwrap();
    assert!(layouts.submitted.is_none() && layouts.pending == Some(at("one", 1, one)));
    store
        .mark_submitted(&session, &provider, &first, one.saturating_add(1))
        .await
        .unwrap();
    assert!(
        store
            .load(&session)
            .await
            .unwrap()
            .layouts(&provider, &first)
            .unwrap()
            .submitted
            .is_none()
    );
    let entries = stored_json(&root).await;
    store
        .mark_submitted(&session, &provider, &first, one)
        .await
        .unwrap();
    assert_eq!(stored_json(&root).await, entries);
    let two = save_layout(model_layout("second", "two", 2), None).await;
    let three = save_layout(
        model_layout("first", "three", 3),
        Some(model_layout("first", "one", 1)),
    )
    .await;
    let restarted = SqliteContextStateStore::new(&root)
        .load(&session)
        .await
        .unwrap();
    let first_layouts = restarted.layouts(&provider, &first).unwrap();
    assert!(
        first_layouts.submitted
            == Some(RequestLayout {
                observed: true,
                ..at("one", 1, one)
            })
    );
    assert!(first_layouts.pending == Some(at("three", 3, three)));
    let second_layouts = restarted.layouts(&provider, &second).unwrap();
    assert!(
        second_layouts.submitted.is_none() && second_layouts.pending == Some(at("two", 2, two))
    );
    let compacted = vec![file_entry(
        Path::new("a"),
        "e",
        ContextEntryState::Current,
        "current",
    )];
    assert!(
        store
            .save_compacted(
                &session,
                three,
                compacted.clone(),
                model_layout("first", "three", 9)
            )
            .await
            .unwrap()
    );
    store
        .mark_submitted(&session, &provider, &first, three)
        .await
        .unwrap();
    let after = store.load(&session).await.unwrap();
    assert!(
        after
            .entries
            .iter()
            .map(|entry| entry.text.as_str())
            .eq(["current"])
    );
    let first_layouts = after.layouts(&provider, &first).unwrap();
    assert!(
        first_layouts.submitted == Some(at("three", 9, after.generation))
            && first_layouts.pending.is_none()
    );
    let unchanged = stored_json(&root).await;
    assert!(
        !store
            .save_compacted(&session, three, compacted, model_layout("first", "four", 4))
            .await
            .unwrap()
    );
    assert_eq!(stored_json(&root).await, unchanged);
    let first_layouts = store.load(&session).await.unwrap();
    assert!(
        first_layouts
            .layouts(&provider, &first)
            .unwrap()
            .submitted
            .as_ref()
            .is_some_and(|layout| layout.items == [9])
    );
    fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn cache_observations_are_kept_per_provider_and_model_across_sessions() {
    let root = std::env::temp_dir().join(format!("cache-observations-{}", Ulid::generate()));
    fs::create_dir(&root).await.unwrap();
    let store = SqliteContextStateStore::new(&root);
    let provider = ProviderId::new("provider");
    let observation = CacheObservation {
        writes: true,
        tokens_permille: Some(1100),
    };
    store
        .save_cache_observation(&provider, &ModelId::new("model/a"), &observation)
        .await
        .unwrap();
    let restarted = SqliteContextStateStore::new(&root);
    assert!(
        restarted
            .cache_observation(&provider, &ModelId::new("model/a"))
            .await
            .unwrap()
            == Some(observation)
    );
    assert!(
        restarted
            .cache_observation(&provider, &ModelId::new("model/b"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        restarted
            .cache_observation(&ProviderId::new("other"), &ModelId::new("model/a"))
            .await
            .unwrap()
            .is_none()
    );
    let legacy = layout::observation_id(&provider, &ModelId::new("model/c")).unwrap();
    restarted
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
        restarted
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
mod texts;

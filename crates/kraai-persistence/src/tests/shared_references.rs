use super::*;

async fn revisions(persistence: &Persistence) -> Vec<i64> {
    let mut revisions = Vec::new();
    for id in ["fork-a", "fork-b"] {
        revisions.push(
            persistence
                .sessions()
                .observe(&SessionId::new(id))
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("Missing fork {id}"))
                .revision,
        );
    }
    revisions
}

async fn ensure_revisions_advanced(persistence: &Persistence, before: Vec<i64>) {
    assert!(
        revisions(persistence).await
            == before
                .iter()
                .map(|revision| revision + 1)
                .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn exclusive_writes_notify_shared_tips_and_descendant_forks_once() {
    let directory = tempfile::tempdir().unwrap();
    let db = Persistence::open_exclusive(directory.path()).await.unwrap();
    db.sessions().save(&session("fork-a")).await.unwrap();
    let mut root = db
        .conversations()
        .append_message(request("fork-a", "original"))
        .await
        .unwrap()
        .message;
    let mut fork = session("fork-b");
    fork.tip_id = Some(root.id.clone());
    db.sessions().save(&fork).await.unwrap();

    for (depth, text) in [(0, "shared tip"), (2, "shared ancestor")] {
        append_chain(&db, "fork-b", depth).await;
        let before = revisions(&db).await;
        root.content = ConversationItem::User {
            content: text.into(),
        };
        db.messages().save(&root).await.unwrap();
        ensure_revisions_advanced(&db, before).await;
    }

    move_tip(&db, "fork-b", None).await;
    let before = revisions(&db).await;
    db.messages().save(&root).await.unwrap();
    assert_eq!(revisions(&db).await, [before[0] + 1, before[1]]);
}

#[tokio::test]
async fn exclusive_unlinked_writes_inherit_the_parent_session() {
    let directory = tempfile::tempdir().unwrap();
    let db = Persistence::open_exclusive(directory.path()).await.unwrap();
    for id in ["fork-a", "fork-b"] {
        db.sessions().save(&session(id)).await.unwrap();
    }
    let mut child = db
        .conversations()
        .append_message(request("fork-a", "parent"))
        .await
        .unwrap()
        .message;
    child.parent_id = Some(child.id.clone());
    child.id = MessageId::new("unlinked-child");
    let before = revisions(&db).await;
    db.messages().save(&child).await.unwrap();
    assert_eq!(revisions(&db).await, [before[0] + 1, before[1]]);

    child.parent_id = None;
    db.messages().save(&child).await.unwrap();
    assert_eq!(revisions(&db).await, [before[0] + 2, before[1]]);
}

#[tokio::test]
async fn shared_records_fence_and_notify_every_surviving_fork() {
    let directory = tempfile::tempdir().unwrap();
    let a = open_persistence(directory.path()).await.unwrap();
    a.sessions().save(&session("original")).await.unwrap();
    let root = a
        .conversations()
        .append_message(request("original", "original"))
        .await
        .unwrap();
    let checkpoint = CompactionCheckpoint {
        covered_through: root.message.id.clone(),
        superseded_usage: Vec::new(),
        previous_boundary: None,
        replacement: vec![ConversationItem::User {
            content: "summary".into(),
        }],
        model_id: kraai_types::ModelId::new("model"),
        provider_id: kraai_types::ProviderId::new("provider"),
        prompt_version: 1,
        usage: None,
    };
    a.compactions().save(&checkpoint).await.unwrap();
    for id in ["fork-a", "fork-b"] {
        let mut fork = session(id);
        fork.tip_id = Some(root.message.id.clone());
        a.sessions().save(&fork).await.unwrap();
        for _ in 0..3 {
            a.conversations()
                .append_message(request(id, "fork child"))
                .await
                .unwrap();
        }
    }
    a.sessions()
        .delete(&SessionId::new("original"))
        .await
        .unwrap();
    let b = open_persistence(directory.path()).await.unwrap();
    let observer = open_persistence(directory.path()).await.unwrap();
    a.sessions()
        .claim_turn(&SessionId::new("fork-b"))
        .await
        .unwrap();
    b.sessions()
        .claim_turn(&SessionId::new("fork-a"))
        .await
        .unwrap();
    let before = revisions(&observer).await;
    let mut changed = root.message.clone();
    changed.content = ConversationItem::User {
        content: "changed".into(),
    };
    assert!(observer.messages().save(&changed).await.is_err());
    assert!(observer.messages().delete(&changed.id).await.is_err());
    assert!(observer.compactions().save(&checkpoint).await.is_err());
    assert!(observer.compactions().delete(&changed.id).await.is_err());
    assert!(a.messages().save(&changed).await.is_err());
    assert!(b.messages().save(&changed).await.is_err());
    assert!(b.compactions().save(&checkpoint).await.is_err());
    assert!(revisions(&observer).await == before);
    assert!(
        observer
            .messages()
            .get(&changed.id)
            .await
            .unwrap()
            .is_some_and(|message| message.content.text() == Some("original"))
    );
    assert!(
        observer
            .compactions()
            .get(&changed.id)
            .await
            .unwrap()
            .as_ref()
            == Some(&checkpoint)
    );
    for id in ["fork-a", "fork-b"] {
        assert!(
            observer
                .messages()
                .read_conversation(&SessionId::new(id), usize::MAX)
                .await
                .unwrap()
                .is_some()
        );
    }
    a.sessions()
        .release_turn(&SessionId::new("fork-b"))
        .await
        .unwrap();
    let before = revisions(&observer).await;
    b.messages().save(&changed).await.unwrap();
    ensure_revisions_advanced(&observer, before).await;
    let before = revisions(&observer).await;
    b.compactions().save(&checkpoint).await.unwrap();
    ensure_revisions_advanced(&observer, before).await;
    let before = revisions(&observer).await;
    b.compactions().delete(&changed.id).await.unwrap();
    ensure_revisions_advanced(&observer, before).await;
    b.sessions()
        .release_turn(&SessionId::new("fork-a"))
        .await
        .unwrap();
    let before = revisions(&observer).await;
    observer.messages().save(&changed).await.unwrap();
    ensure_revisions_advanced(&observer, before).await;
    let before = revisions(&observer).await;
    observer.compactions().save(&checkpoint).await.unwrap();
    ensure_revisions_advanced(&observer, before).await;
    let before = revisions(&observer).await;
    observer.compactions().delete(&changed.id).await.unwrap();
    ensure_revisions_advanced(&observer, before).await;
}

#[tokio::test]
async fn new_unlinked_children_are_fenced_by_surviving_parent_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open_persistence(directory.path()).await.unwrap();
    owner.sessions().save(&session("original")).await.unwrap();
    let mut root = owner
        .conversations()
        .append_message(request("original", "parent"))
        .await
        .unwrap()
        .message;
    let mut fork = session("fork");
    fork.tip_id = Some(root.id.clone());
    owner.sessions().save(&fork).await.unwrap();
    owner
        .sessions()
        .delete(&SessionId::new("original"))
        .await
        .unwrap();
    owner
        .sessions()
        .claim_turn(&SessionId::new("fork"))
        .await
        .unwrap();
    let observer = open_persistence(directory.path()).await.unwrap();
    root.parent_id = Some(root.id.clone());
    root.id = MessageId::new("unlinked-child");
    assert!(observer.messages().save(&root).await.is_err());
    assert!(observer.messages().get(&root.id).await.unwrap().is_none());
    owner.messages().save(&root).await.unwrap();
    assert!(observer.messages().get(&root.id).await.unwrap().is_some());
    assert!(observer.messages().save(&root).await.is_err());
    root.parent_id = None;
    assert!(observer.messages().save(&root).await.is_err());
}

#[tokio::test]
async fn deleted_original_lease_cannot_mutate_retained_history() {
    let directory = tempfile::tempdir().unwrap();
    let stale_owner = open_persistence(directory.path()).await.unwrap();
    stale_owner
        .sessions()
        .save(&session("original"))
        .await
        .unwrap();
    stale_owner
        .sessions()
        .claim_turn(&SessionId::new("original"))
        .await
        .unwrap();
    let mut root = stale_owner
        .conversations()
        .append_message(request("original", "retained"))
        .await
        .unwrap()
        .message;
    let mut fork = session("fork");
    fork.tip_id = Some(root.id.clone());
    stale_owner.sessions().save(&fork).await.unwrap();
    stale_owner
        .sessions()
        .delete(&SessionId::new("original"))
        .await
        .unwrap();
    root.content = ConversationItem::User {
        content: "stale owner change".into(),
    };
    assert!(stale_owner.messages().save(&root).await.is_err());
    assert!(stale_owner.messages().delete(&root.id).await.is_err());
    let observer = open_persistence(directory.path()).await.unwrap();
    assert!(
        observer
            .messages()
            .get(&root.id)
            .await
            .unwrap()
            .is_some_and(|message| message.content.text() == Some("retained"))
    );
    observer.messages().save(&root).await.unwrap();
    assert!(stale_owner.messages().save(&root).await.is_err());
    stale_owner
        .sessions()
        .release_turn(&SessionId::new("original"))
        .await
        .unwrap();
    stale_owner.messages().save(&root).await.unwrap();
}

async fn append_chain(persistence: &Persistence, id: &str, count: usize) -> Vec<MessageId> {
    let mut ids = Vec::new();
    for _ in 0..count {
        let appended = persistence
            .conversations()
            .append_message(request(id, "text"))
            .await
            .unwrap();
        ids.push(appended.message.id);
    }
    ids
}

async fn move_tip(persistence: &Persistence, id: &str, tip: Option<&MessageId>) {
    let mut moved = persistence
        .sessions()
        .get(&SessionId::new(id))
        .await
        .unwrap()
        .unwrap();
    moved.tip_id = tip.cloned();
    persistence.sessions().save(&moved).await.unwrap();
}

#[tokio::test]
async fn deleting_a_chain_keeps_what_another_session_reaches() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence.sessions().save(&session("chat")).await.unwrap();
    let chain = append_chain(&persistence, "chat", 6).await;
    let mut fork = session("fork");
    fork.tip_id = Some(chain[3].clone());
    persistence.sessions().save(&fork).await.unwrap();
    let continued = append_chain(&persistence, "fork", 1).await;
    move_tip(&persistence, "chat", Some(&chain[0])).await;

    let newest_first: Vec<_> = chain[1..].iter().rev().cloned().collect();
    persistence
        .sessions()
        .delete_unreferenced_messages(&newest_first)
        .await
        .unwrap();

    assert_eq!(
        persistence.messages().list_ids().await.unwrap(),
        chain[..4].iter().chain(&continued).cloned().collect()
    );
}

#[tokio::test]
async fn deleting_messages_keeps_only_those_of_a_session_another_client_owns() {
    let directory = tempfile::tempdir().unwrap();
    let owner = open_persistence(directory.path()).await.unwrap();
    for id in ["owned", "free"] {
        owner.sessions().save(&session(id)).await.unwrap();
    }
    let owned = append_chain(&owner, "owned", 1).await;
    let free = append_chain(&owner, "free", 2).await;
    move_tip(&owner, "owned", None).await;
    move_tip(&owner, "free", None).await;
    owner
        .sessions()
        .claim_turn(&SessionId::new("owned"))
        .await
        .unwrap();

    let observer = open_persistence(directory.path()).await.unwrap();
    observer
        .sessions()
        .delete_unreferenced_messages(&[free[1].clone(), owned[0].clone(), free[0].clone()])
        .await
        .unwrap();

    assert_eq!(
        observer.messages().list_ids().await.unwrap(),
        owned.into_iter().collect()
    );
}

#[tokio::test]
async fn a_failed_deletion_deletes_none_of_the_messages() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    persistence.sessions().save(&session("chat")).await.unwrap();
    let chain = append_chain(&persistence, "chat", 3).await;
    move_tip(&persistence, "chat", None).await;
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection
        .execute_batch(&format!(
            "CREATE TRIGGER fail BEFORE DELETE ON records WHEN OLD.id = '{}'
             BEGIN SELECT RAISE(FAIL, 'injected failure'); END;",
            chain[0]
        ))
        .unwrap();

    let newest_first: Vec<_> = chain.iter().rev().cloned().collect();
    assert!(
        persistence
            .sessions()
            .delete_unreferenced_messages(&newest_first)
            .await
            .is_err()
    );
    assert_eq!(
        persistence.messages().list_ids().await.unwrap(),
        chain.into_iter().collect()
    );
}

#[tokio::test]
async fn an_upgraded_database_keeps_the_history_behind_an_unreadable_message() {
    let directory = tempfile::tempdir().unwrap();
    let persistence = open_persistence(directory.path()).await.unwrap();
    for id in ["damaged", "chat"] {
        persistence.sessions().save(&session(id)).await.unwrap();
    }
    let damaged = append_chain(&persistence, "damaged", 3).await;
    let chat = append_chain(&persistence, "chat", 1).await;
    move_tip(&persistence, "chat", None).await;
    persistence
        .sessions()
        .sqlite_database()
        .close()
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(directory.path().join("kraai.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE records SET data = '{' WHERE id = ?1",
            [damaged[1].as_str()],
        )
        .unwrap();
    connection
        .execute_batch("DROP INDEX records_unreadable_messages; PRAGMA user_version = 8;")
        .unwrap();
    drop(connection);

    let upgraded = open_persistence(directory.path()).await.unwrap();
    for id in [&damaged[0], &chat[0]] {
        upgraded
            .sessions()
            .delete_unreferenced_messages(std::slice::from_ref(id))
            .await
            .unwrap();
    }
    assert_eq!(
        upgraded.messages().list_ids().await.unwrap(),
        damaged.iter().chain(&chat).cloned().collect()
    );

    move_tip(&upgraded, "damaged", None).await;
    upgraded
        .sessions()
        .delete_unreferenced_messages(&chat)
        .await
        .unwrap();
    assert_eq!(
        upgraded.messages().list_ids().await.unwrap(),
        damaged.into_iter().collect()
    );
}

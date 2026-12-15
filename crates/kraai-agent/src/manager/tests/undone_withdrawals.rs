use super::super::*;
use super::common::{cleanup_dir, test_manager};
use super::file_context::{Build, file_contexts, open, say, send_with};

async fn send(manager: &AgentManager, session: &SessionId) -> Vec<String> {
    file_contexts(&send_with(manager, session, Build::default()).await)
}

fn withdrawals(shown: &[String]) -> usize {
    shown
        .iter()
        .filter(|text| text.contains("earlier snapshots of it are outdated"))
        .count()
}

#[tokio::test]
async fn undoing_the_turn_that_withdrew_a_deleted_file_still_withdraws_its_snapshot() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("deleted.txt");
    tokio::fs::write(&path, "contents\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &path).await;
    assert!(send(&manager, &session).await[0].contains("1|contents"));
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "second").await;
    tokio::fs::remove_file(&path).await.unwrap();
    let closed = send(&manager, &session).await;
    assert_eq!(withdrawals(&closed), 1);
    assert!(closed[1].contains("automatically closed because it no longer exists"));

    manager.undo_last_user_message(&session).await.unwrap();
    say(&manager, &session, ChatRole::User, "again").await;
    let shown = send(&manager, &session).await;
    assert_eq!(shown.len(), 2, "{shown:#?}");
    assert!(shown[0].contains("1|contents"));
    assert_eq!(withdrawals(&shown), 1);
    assert!(shown[1].contains("deleted.txt was closed"));

    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "later").await;
    assert_eq!(send(&manager, &session).await, shown);
    cleanup_dir(root).await;
}

#[tokio::test]
async fn undoing_a_change_to_an_open_file_shows_its_current_contents_without_a_withdrawal() {
    let (manager, root) = test_manager().await;
    let session = manager.create_session().await.unwrap();
    let path = root.join("changed.txt");
    tokio::fs::write(&path, "v1\n").await.unwrap();
    say(&manager, &session, ChatRole::User, "first").await;
    open(&manager, &session, &path).await;
    send(&manager, &session).await;
    say(&manager, &session, ChatRole::Assistant, "work").await;
    say(&manager, &session, ChatRole::User, "second").await;
    tokio::fs::write(&path, "v2\n").await.unwrap();
    assert_eq!(send(&manager, &session).await.len(), 2);

    manager.undo_last_user_message(&session).await.unwrap();
    say(&manager, &session, ChatRole::User, "again").await;
    let shown = send(&manager, &session).await;
    assert_eq!(shown.len(), 2, "{shown:#?}");
    assert!(shown[0].contains("1|v1"));
    assert!(shown[1].contains("1|v2"));
    assert_eq!(withdrawals(&shown), 0);
    cleanup_dir(root).await;
}

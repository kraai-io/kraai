use super::{move_legacy_state, rename_unless_moved};

#[test]
fn old_state_moves_under_data_without_replacing_newer_state() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    std::fs::create_dir_all(root.join("provider-state/openai-codex")).unwrap();
    std::fs::write(root.join("provider-state/openai-codex/auth.json"), "old").unwrap();
    std::fs::create_dir_all(root.join("workspaces")).unwrap();
    std::fs::create_dir_all(root.join("data/workspaces")).unwrap();
    std::fs::write(root.join("data/workspaces/kept.json"), "new").unwrap();

    move_legacy_state(root).unwrap();
    move_legacy_state(root).unwrap();

    assert_eq!(
        std::fs::read_to_string(root.join("data/provider-state/openai-codex/auth.json")).unwrap(),
        "old"
    );
    assert!(!root.join("provider-state").exists());
    assert!(root.join("workspaces").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("data/workspaces/kept.json")).unwrap(),
        "new"
    );
    assert!(!root.join("data/mcp-auth").exists());
}

#[test]
fn a_move_that_fails_is_reported_and_leaves_the_old_state_in_place() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    std::fs::create_dir_all(root.join("workspaces")).unwrap();
    std::fs::write(root.join("data"), "not a directory").unwrap();

    assert!(move_legacy_state(root).is_err());
    assert!(root.join("workspaces").is_dir());
}

#[test]
fn a_folder_another_process_already_moved_is_not_a_failure() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    std::fs::create_dir_all(root.join("data/workspaces")).unwrap();

    rename_unless_moved(&root.join("workspaces"), &root.join("data/workspaces")).unwrap();
    assert!(rename_unless_moved(&root.join("mcp-auth"), &root.join("data/mcp-auth")).is_err());
}

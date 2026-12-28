use super::*;
use kraai_types::MessageId;

#[test]
fn line_numbering_preserves_blank_lines_line_endings_and_unicode() {
    for (input, expected) in [
        ("", ""),
        ("\n", "1|\n"),
        ("\n\n", "1|\n2|\n"),
        ("one\n", "1|one\n"),
        ("one\r\ntwo\n\n", "1|one\r\n2|two\n3|\n"),
        ("one\rtwo", "1|one\rtwo"),
        ("é\n模型\n🦀", "1|é\n2|模型\n3|🦀"),
    ] {
        let mut formatted = String::new();
        append_text_with_line_numbers(&mut formatted, input);
        assert_eq!(formatted, expected);
    }
}

#[test]
fn numbered_contents_can_be_used_for_exact_edits_without_losing_line_endings() {
    for contents in [
        "",
        "\n",
        "alpha\r\nbeta\r\n",
        "alpha\r\nbeta\nlast",
        "α\n終",
    ] {
        let mut numbered = String::new();
        append_text_with_line_numbers(&mut numbered, contents);
        let old_text: String = numbered
            .split_inclusive('\n')
            .filter_map(|line| line.split_once('|').map(|(_, text)| text))
            .collect();
        assert_eq!(old_text, contents);
        let edited = kraai_workspace_fs::apply_exact_edits(
            std::path::Path::new("fixture"),
            contents,
            &[kraai_workspace_fs::ExactTextEdit {
                start_line: 1,
                end_line: contents.split_inclusive('\n').count().max(1) as u32,
                old_text,
                new_text: String::from("replacement\r\n"),
            }],
        );
        assert_eq!(edited.ok().as_deref(), Some("replacement\r\n"));
    }
}

fn message(
    id: &str,
    content: kraai_types::ConversationItem,
) -> crate::turn_history::HistoryMessage {
    kraai_types::Message {
        id: MessageId::new(id),
        parent_id: None,
        content,
        status: kraai_types::MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    }
    .into()
}

fn section(key: &'static str, text: &str) -> InstructionSection {
    InstructionSection {
        key,
        label: format!("{key} label"),
        text: text.into(),
    }
}

fn user(id: &str) -> crate::turn_history::HistoryMessage {
    message(
        id,
        kraai_types::ConversationItem::User {
            content: "request".into(),
        },
    )
}

fn reply(id: &str) -> crate::turn_history::HistoryMessage {
    message(
        id,
        kraai_types::ConversationItem::Assistant { items: Vec::new() },
    )
}

fn file_source(path: &str, opened: &str) -> ContextSource {
    ContextSource::File {
        path: path.into(),
        opened_event: opened.into(),
    }
}

fn instruction_source(key: &str) -> ContextSource {
    ContextSource::Instruction {
        key: key.into(),
        label: format!("{key} label"),
    }
}

fn entry(
    anchor: Option<&str>,
    source: ContextSource,
    state: ContextEntryState,
    text: &str,
) -> ContextEntry {
    ContextEntry {
        id: None,
        anchor: anchor.map(MessageId::new),
        source,
        state,
        text: text.into(),
        changes: 0,
        changed_at: 0,
        added: false,
    }
}

fn read(path: &str, opened: &str, result: Result<&str, &str>) -> FileRead {
    FileRead {
        opened: OpenedFile {
            path: path.into(),
            scope: OpenFileScope::Host,
            opened_event: opened.into(),
            message_id: None,
            known: None,
        },
        shown: path.into(),
        result: result
            .map(|text| FileText::Rendered(text.into()))
            .map_err(str::to_string),
        digest: None,
    }
}

fn update(
    previous: Vec<ContextEntry>,
    files: Vec<FileRead>,
    instructions: Vec<InstructionSection>,
    history: &[crate::turn_history::HistoryMessage],
    compacted: bool,
) -> EntryUpdate {
    update_entries(
        previous,
        files,
        instructions,
        history,
        compacted,
        7,
        Path::new("workspace"),
    )
}

use ContextEntryState::{Current, Notice, Superseded, Withdrawal};

#[test]
fn a_changed_file_appends_a_full_snapshot_and_leaves_the_old_one_in_place() {
    let history = [user("first"), reply("reply"), user("next")];
    let previous = vec![
        entry(Some("first"), file_source("a", "e1"), Current, "a v1"),
        entry(Some("first"), file_source("b", "e1"), Current, "b"),
    ];
    let updated = update(
        previous,
        vec![read("a", "e1", Ok("a v2")), read("b", "e1", Ok("b"))],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(
        updated.entries,
        [
            entry(Some("first"), file_source("a", "e1"), Superseded, "a v1"),
            entry(Some("first"), file_source("b", "e1"), Current, "b"),
            ContextEntry {
                changes: 1,
                changed_at: 7,
                ..entry(Some("next"), file_source("a", "e1"), Current, "a v2")
            },
        ]
    );
    assert!(
        updated.mutations.is_empty()
            && updated.file_notifications.is_empty()
            && updated.sections.is_empty()
    );
}

#[test]
fn reopening_unchanged_contents_keeps_the_shown_snapshot() {
    let history = [user("first")];
    let previous = vec![entry(Some("first"), file_source("a", "e1"), Current, "a")];
    let updated = update(
        previous.clone(),
        vec![read("a", "e2", Ok("a"))],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(updated.entries, previous);
}

#[test]
fn closing_supersedes_the_snapshot_and_withdraws_it_once() {
    let history = [user("first"), reply("reply"), user("next")];
    let previous = vec![
        entry(
            Some("first"),
            file_source("closed", "e1"),
            Current,
            "closed",
        ),
        entry(
            Some("first"),
            file_source("deleted", "e1"),
            Current,
            "deleted",
        ),
        entry(Some("first"), file_source("kept", "e1"), Current, "kept"),
    ];
    let updated = update(
        previous,
        vec![
            read("deleted", "e1", Err("it no longer exists")),
            read("never shown", "e2", Err("it no longer exists")),
            read("kept", "e1", Ok("kept")),
        ],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(
        updated.entries,
        [
            entry(
                Some("first"),
                file_source("closed", "e1"),
                Superseded,
                "closed"
            ),
            entry(
                Some("first"),
                file_source("deleted", "e1"),
                Superseded,
                "deleted"
            ),
            entry(Some("first"), file_source("kept", "e1"), Current, "kept"),
            ContextEntry {
                changed_at: 7,
                ..entry(
                    Some("next"),
                    file_source("deleted", "e1"),
                    Withdrawal,
                    "deleted was automatically closed because it no longer exists; earlier snapshots of it are outdated."
                )
            },
            ContextEntry {
                changed_at: 7,
                ..entry(
                    Some("next"),
                    file_source("never shown", "e2"),
                    Notice,
                    "never shown was automatically closed because it no longer exists."
                )
            },
            ContextEntry {
                changed_at: 7,
                ..entry(
                    Some("next"),
                    file_source("closed", "e1"),
                    Withdrawal,
                    "closed was closed; earlier snapshots of it are outdated."
                )
            },
        ]
    );
    assert_eq!(updated.mutations.len(), 2);
    assert_eq!(
        updated.file_notifications,
        [
            "deleted was automatically closed because it no longer exists.",
            "never shown was automatically closed because it no longer exists.",
        ]
    );
    let again = update(
        updated.entries.clone(),
        vec![read("kept", "e1", Ok("kept"))],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(again.entries, updated.entries);
}

#[test]
fn instruction_changes_supersede_withdraw_and_add_sections() {
    let history = [user("first"), reply("reply"), user("next")];
    let previous = vec![
        entry(None, instruction_source("kept"), Current, "same"),
        entry(None, instruction_source("changed"), Current, "old"),
        entry(None, instruction_source("removed"), Current, "gone"),
    ];
    let updated = update(
        previous,
        Vec::new(),
        vec![
            section("kept", "same"),
            section("changed", "new"),
            section("added", "added"),
        ],
        &history,
        false,
    );
    let at_next = |source, state, text: &str, changes| ContextEntry {
        changes,
        changed_at: 7,
        ..entry(Some("next"), source, state, text)
    };
    assert_eq!(
        updated.entries,
        [
            entry(None, instruction_source("kept"), Current, "same"),
            entry(None, instruction_source("changed"), Superseded, "old"),
            entry(None, instruction_source("removed"), Superseded, "gone"),
            at_next(
                instruction_source("removed"),
                Withdrawal,
                "removed label was removed; its instructions no longer apply.",
                0
            ),
            at_next(instruction_source("changed"), Current, "new", 1),
            ContextEntry {
                added: true,
                ..at_next(instruction_source("added"), Current, "added", 0)
            },
        ]
    );
    assert_eq!(
        notifications(Vec::new(), &updated.sections),
        [
            "removed label was removed; its instructions no longer apply.",
            "changed label changed; the version below replaces the earlier one.",
            "added label was added.",
        ]
    );
}

#[test]
fn entries_behind_a_compaction_or_undo_leave_or_move_to_the_retained_history() {
    let history = [user("next")];
    let previous = vec![
        entry(Some("gone"), file_source("a", "e1"), Superseded, "a v1"),
        entry(Some("gone"), file_source("a", "e1"), Current, "a v2"),
        entry(Some("gone"), instruction_source("rules"), Current, "rules"),
    ];
    let files = || vec![read("a", "e1", Ok("a v2"))];
    let sections = || vec![section("rules", "rules")];
    let compacted = update(previous.clone(), files(), sections(), &history, true);
    assert_eq!(
        compacted.entries,
        [
            entry(None, file_source("a", "e1"), Current, "a v2"),
            entry(None, instruction_source("rules"), Current, "rules"),
        ]
    );
    let undone = update(previous, files(), sections(), &history, false);
    assert_eq!(
        undone.entries,
        [
            entry(Some("next"), file_source("a", "e1"), Current, "a v2"),
            entry(Some("next"), instruction_source("rules"), Current, "rules"),
        ]
    );
}

#[test]
fn snapshot_paths_are_workspace_relative_and_drop_verbatim_prefixes() {
    let workspace = Path::new("workspace");
    let inside = workspace.join("src").join("lib.rs");
    assert_eq!(
        display_path(&inside, workspace),
        Path::new("src").join("lib.rs").display().to_string()
    );
    let outside = Path::new("elsewhere").join("notes.txt");
    assert_eq!(
        display_path(&outside, workspace),
        outside.display().to_string()
    );
    for (verbatim, plain) in [
        (r"\\?\C:\Users\notes.txt", r"C:\Users\notes.txt"),
        (
            r"\\?\UNC\server\share\notes.txt",
            r"\\server\share\notes.txt",
        ),
        (r"\\?\Volume{1}\notes.txt", r"\\?\Volume{1}\notes.txt"),
    ] {
        assert_eq!(
            without_verbatim_prefix(Path::new(verbatim)),
            Path::new(plain)
        );
    }
}

#[test]
fn rendered_snapshot_names_the_file_and_numbers_lines() {
    assert_eq!(
        render_file("src/lib.rs", "one\ntwo"),
        "Opened file: src/lib.rs\n```text\n1|one\n2|two\n```\nNo newline at end of file."
    );
}

fn read_known(text: &str, digest: &str, known: Option<&str>) -> FileRead {
    let mut read = read("a", "e1", Ok(text));
    read.digest = Some(digest.into());
    read.opened.known = known.map(String::from);
    read
}

fn shown(digest: &str) -> ContextStateMutation {
    ContextStateMutation::ShowFile {
        path: "a".into(),
        digest: Some(digest.into()),
    }
}

#[test]
fn a_file_the_model_changed_only_through_its_own_edits_is_not_shown_again() {
    let history = [user("first"), reply("reply"), user("next")];
    let base = entry(Some("first"), file_source("a", "e1"), Current, "v1");
    let changed = |text: &str, changes, state| ContextEntry {
        changes,
        changed_at: 7,
        ..entry(Some("next"), file_source("a", "e1"), state, text)
    };
    let superseded = ContextEntry {
        state: Superseded,
        ..base.clone()
    };

    let edited = update(
        vec![base.clone()],
        vec![read_known("v2", "d2", Some("d2"))],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(
        edited.entries,
        [
            superseded.clone(),
            changed("v2", 1, ContextEntryState::Edited)
        ]
    );
    assert!(edited.mutations.is_empty());
    assert_eq!(
        render::render_entries(&edited.entries),
        [Some("v1".into()), None]
    );

    let edited_again = update(
        edited.entries,
        vec![read_known("v3", "d3", Some("d3"))],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(
        edited_again.entries,
        [
            superseded.clone(),
            changed("v3", 2, ContextEntryState::Edited)
        ]
    );

    let failed = update(
        edited_again.entries,
        vec![read_known("v3", "d3", None)],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(failed.entries, [superseded, changed("v3", 3, Current)]);
    assert_eq!(failed.mutations, [shown("d3")]);

    let outside = update(
        vec![base.clone()],
        vec![read_known("v2", "d2", Some("d1"))],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(outside.entries[1], changed("v2", 1, Current));
    assert_eq!(outside.mutations, [shown("d2")]);

    let unchanged = update(
        vec![base.clone()],
        vec![read_known("v1", "d1", None)],
        Vec::new(),
        &history,
        false,
    );
    assert_eq!(unchanged.entries, [base]);
    assert_eq!(unchanged.mutations, [shown("d1")]);
}

#[test]
fn an_edited_file_that_closes_is_withdrawn_after_its_last_shown_snapshot() {
    let history = [user("first"), user("next")];
    let previous = vec![
        entry(Some("first"), file_source("a", "e1"), Superseded, "v1"),
        entry(
            Some("first"),
            file_source("a", "e1"),
            ContextEntryState::Edited,
            "v2",
        ),
    ];
    let updated = update(previous, Vec::new(), Vec::new(), &history, false);
    assert_eq!(
        updated.entries,
        [
            entry(Some("first"), file_source("a", "e1"), Superseded, "v1"),
            ContextEntry {
                changed_at: 7,
                ..entry(
                    Some("next"),
                    file_source("a", "e1"),
                    Withdrawal,
                    "a was closed; earlier snapshots of it are outdated."
                )
            },
        ]
    );
}

#[test]
fn snapshot_reuse_checks_the_entire_rendering() {
    for contents in ["", "a", "a\n", "a\r\n", "\n\n", "界|x\n2|y\n```", "a\nb"] {
        let previous = render_file("a", contents);
        assert!(matches_snapshot(&previous, "a", contents));
        assert!(!matches_snapshot(&previous, "b", contents));
        assert!(!matches_snapshot(&previous, "a", &format!("{contents}\n")));
        assert!(!matches_snapshot(&format!("{previous}x"), "a", contents));
    }
}

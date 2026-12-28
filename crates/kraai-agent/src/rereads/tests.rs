use kraai_execution_types::{ScriptExecutionOutcome, ScriptExecutionStatus};
use kraai_types::{AbridgedOutput, MessageContent, ToolCallId};

fn opened(path: &Path, scope: OpenFileScope) -> OpenedFile {
    OpenedFile {
        path: path.to_owned(),
        scope,
        opened_event: String::from("event"),
        message_id: None,
        known: None,
    }
}

use super::*;

pub(super) fn source(lines: usize) -> String {
    (1..=lines)
        .map(|line| format!("    let value_{line} = compute_something_long({line});\n"))
        .collect()
}

#[test]
fn unchanged_reread_points_to_the_earlier_read() {
    let file = source(40);
    let files = [ReadFile::new("src/lib.rs", &file)];
    let abridged = abridge(&file, &files, &[&file, "other output\n"]).unwrap();
    assert_eq!(
        abridged,
        Abridged {
            stdout: String::from(
                "[src/lib.rs lines 1-40 unchanged since you read them 2 tool results ago]\n"
            ),
            references: vec![0],
            files: vec![0],
        }
    );
}

#[test]
fn first_read_and_small_rereads_stay_verbatim() {
    let file = source(40);
    let files = [ReadFile::new("src/lib.rs", &file)];
    assert_eq!(abridge(&file, &files, &[]), None);
    assert_eq!(abridge(&file, &files, &["unrelated\n"]), None);
    let small: String = file
        .lines()
        .take(3)
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(abridge(&small, &files, &[&file]), None);
}

#[test]
fn changed_lines_stay_and_unchanged_lines_point_back() {
    let old = source(40);
    let new = old.replace(
        "    let value_20 = compute_something_long(20);\n",
        "    let value_20 = changed();\n",
    );
    let files = [ReadFile::new("src/lib.rs", &new)];
    let abridged = abridge(&new, &files, &[&old]).unwrap();
    assert_eq!(
        abridged.stdout,
        "[src/lib.rs lines 1-19 unchanged since you read them 1 tool result ago]\n    let value_20 = changed();\n[src/lib.rs lines 21-40 unchanged since you read them 1 tool result ago]\n"
    );
}

#[test]
fn partial_rereads_only_drop_lines_already_shown() {
    let file = source(80);
    let lines: Vec<_> = file.lines().collect();
    let first_half: String = lines[..40].iter().map(|line| format!("{line}\n")).collect();
    let middle: String = lines[30..50]
        .iter()
        .map(|line| format!("{line}\n"))
        .collect();
    let files = [ReadFile::new("src/lib.rs", &file)];
    let abridged = abridge(&middle, &files, &[&first_half]).unwrap();
    let kept: String = lines[40..50]
        .iter()
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(
        abridged.stdout,
        format!("[src/lib.rs lines 31-40 unchanged since you read them 1 tool result ago]\n{kept}")
    );
}

#[test]
fn numbered_output_matches_numbered_and_plain_reads() {
    let file = source(30);
    let files = [ReadFile::new("src/lib.rs", &file)];
    let cat_n: String = file
        .lines()
        .enumerate()
        .map(|(index, line)| format!("{:>6}\t{line}\n", index + 1))
        .collect();
    let rg: String = file
        .lines()
        .enumerate()
        .map(|(index, line)| format!("{}:{line}\n", index + 1))
        .collect();
    for earlier in [file.as_str(), rg.as_str()] {
        let abridged = abridge(&cat_n, &files, &[earlier]).unwrap();
        assert_eq!(
            abridged.stdout,
            "[src/lib.rs lines 1-30 unchanged since you read them 1 tool result ago]\n"
        );
    }
}

#[test]
fn shifted_line_numbers_do_not_count_as_unchanged() {
    let file = source(30);
    let shifted = format!("// header\n{file}");
    let files = [ReadFile::new("src/lib.rs", &shifted)];
    let numbered_old: String = file
        .lines()
        .enumerate()
        .map(|(index, line)| format!("{}|{line}\n", index + 1))
        .collect();
    let numbered_new: String = shifted
        .lines()
        .enumerate()
        .map(|(index, line)| format!("{}|{line}\n", index + 1))
        .collect();
    assert_eq!(abridge(&numbered_new, &files, &[&numbered_old]), None);
}

#[test]
fn surrounding_output_and_missing_final_newline_are_kept() {
    let file = source(30);
    let stdout = format!("before\n{file}after");
    let files = [ReadFile::new("src/lib.rs", &file)];
    let abridged = abridge(&stdout, &files, &[&file]).unwrap();
    assert_eq!(
        abridged.stdout,
        "before\n[src/lib.rs lines 1-30 unchanged since you read them 1 tool result ago]\nafter"
    );
}

#[test]
fn candidate_files_come_from_paths_the_script_names() {
    let root = std::env::temp_dir().join(format!("kraai-rereads-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(root.join("src")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("src/lib.rs"), "lib\n").unwrap();
    std::fs::write(root.join("notes.md"), "notes\n").unwrap();
    let outside = std::env::temp_dir().join(format!("kraai-outside-{}", ulid::Ulid::generate()));
    std::fs::write(&outside, "outside\n").unwrap();
    let canonical = outside.canonicalize().unwrap();

    let script = format!(
        "open --raw ./src/lib.rs | lines | first 10\ncat \"notes.md\" src/lib.rs missing.rs src {}",
        outside.display()
    );
    let found = |opened: &[OpenedFile]| -> Vec<_> {
        read_candidate_files(&script, &root, opened)
            .into_iter()
            .map(|file| (file.display.replace('\\', "/"), file.text))
            .collect()
    };
    let workspace = [
        (String::from("src/lib.rs"), String::from("lib\n")),
        (String::from("notes.md"), String::from("notes\n")),
    ];
    assert_eq!(found(&[]), workspace);
    let mut with_open_host_file = workspace.to_vec();
    with_open_host_file.push((
        outside.display().to_string().replace('\\', "/"),
        String::from("outside\n"),
    ));
    assert_eq!(
        found(&[opened(&canonical, OpenFileScope::Host)]),
        with_open_host_file
    );
    let workspace_scoped = opened(&canonical, OpenFileScope::Workspace { root: root.clone() });
    assert_eq!(found(&[workspace_scoped]), workspace);

    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_file(&outside).unwrap();
}

fn script_result(abridged: Option<AbridgedOutput>) -> ConversationItem {
    ConversationItem::ScriptResult {
        call_id: ToolCallId::new("call"),
        output: MessageContent::from("full"),
        outcome: ScriptExecutionOutcome {
            status: ScriptExecutionStatus::Completed,
            exit_code: Some(0),
        },
        abridged,
    }
}

fn shown(item: &ConversationItem, retained: &HashSet<&MessageId>) -> String {
    let message = HistoryMessage::from(kraai_types::Message {
        id: MessageId::new("result"),
        parent_id: None,
        content: item.clone(),
        status: kraai_types::MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    });
    request_item(&message, retained, &HashMap::new())
        .display_text()
        .into_owned()
}

#[test]
fn model_sees_the_abridged_text_only_while_its_references_are_in_context() {
    let earlier = MessageId::new(ulid::Ulid::generate());
    let item = script_result(Some(AbridgedOutput {
        text: String::from("short"),
        references: vec![earlier.clone()],
        reminder: false,
    }));
    let text = |retained: &HashSet<&MessageId>| shown(&item, retained);
    assert_eq!(text(&HashSet::from([&earlier])), "short");
    assert_eq!(text(&HashSet::new()), "full");
    assert_eq!(shown(&script_result(None), &HashSet::new()), "full");
}

#[test]
fn a_reminder_counts_only_while_the_model_still_sees_it() {
    let earlier = MessageId::new(ulid::Ulid::generate());
    let abridged = |reminder| {
        script_result(Some(AbridgedOutput {
            text: String::from("short"),
            references: vec![earlier.clone()],
            reminder,
        }))
    };
    let retained = HashSet::from([&earlier]);
    assert!(reminded(&abridged(true), &retained));
    assert!(!reminded(&abridged(true), &HashSet::new()));
    assert!(!reminded(&abridged(false), &retained));
    assert!(!reminded(&script_result(None), &retained));
}

#[test]
fn notices_name_every_file_they_are_about() {
    let (lib, main) = (
        ReadFile::new("src/lib.rs", ""),
        ReadFile::new("src/main.rs", ""),
    );
    assert_eq!(
        reminder(&[&lib, &main]),
        "You read src/lib.rs, src/main.rs before. Open files you reread with `kraai-open-files` so they stay current without rereading."
    );
    assert_eq!(
        already_open(&[&lib]),
        "src/lib.rs is open, so its current contents are already in your context. No need to read it."
    );
    assert_eq!(
        already_open(&[&lib, &main]),
        "src/lib.rs, src/main.rs are open, so their current contents are already in your context. No need to read them."
    );
}

#[test]
fn the_byte_threshold_counts_only_newlines_in_stdout() {
    let line = "x".repeat(99);
    let file = format!("{line}\n").repeat(4);
    let files = || {
        vec![
            ReadFile::new("other", "unrelated"),
            ReadFile::new("src/lib.rs", &file),
        ]
    };
    let shown = shown_files(&file, files());
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].display, "src/lib.rs");
    assert!(shown_files(file.trim_end(), files()).is_empty());
}

#[test]
fn identical_files_are_left_out_of_the_reminder() {
    let file = source(40);
    let files = [
        ReadFile::new("src/a.rs", &file),
        ReadFile::new("src/b.rs", &file),
    ];
    let abridged = abridge(&file, &files, &[&file]).unwrap();
    assert!(abridged.stdout.starts_with("[src/a.rs lines 1-40"));
    assert!(abridged.files.is_empty());
}

#[cfg(unix)]
#[test]
fn an_open_host_file_read_through_a_symlink_is_found() {
    let root = std::env::temp_dir().join(format!("kraai-rereads-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let outside = std::env::temp_dir().join(format!("kraai-outside-{}", ulid::Ulid::generate()));
    std::fs::write(&outside, "outside\n").unwrap();
    let alias = std::env::temp_dir().join(format!("kraai-alias-{}", ulid::Ulid::generate()));
    std::os::unix::fs::symlink(&outside, &alias).unwrap();

    let files = read_candidate_files(
        &format!("cat {}", alias.display()),
        &root,
        &[opened(
            &outside.canonicalize().unwrap(),
            OpenFileScope::Host,
        )],
    );
    let [file] = files.as_slice() else {
        panic!("expected one file, found {}", files.len());
    };
    assert_eq!(file.path, outside.canonicalize().unwrap());
    assert_eq!(file.text, "outside\n");

    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_file(&alias).unwrap();
    std::fs::remove_file(&outside).unwrap();
}

#[test]
fn overlapping_matches_from_different_files_are_left_out_of_the_reminder() {
    let b = source(20);
    let a: String = b.lines().take(10).map(|line| format!("{line}\n")).collect();
    let a = format!("{a}fn only_in_a() {{}}\n");
    let files = [ReadFile::new("src/a.rs", &a), ReadFile::new("src/b.rs", &b)];
    let abridged = abridge(&b, &files, &[&b]).unwrap();
    assert!(abridged.files.is_empty());
}

#[test]
fn a_match_dropped_for_overlap_still_keeps_other_files_out_of_the_reminder() {
    let b = source(20);
    let lines: Vec<_> = b.lines().map(|line| format!("{line}\n")).collect();
    let a = format!("{}fn only_in_a() {{}}\n", lines[..10].concat());
    let c = format!("{}fn only_in_c() {{}}\n", lines[10..].concat());
    let files = [
        ReadFile::new("src/a.rs", &a),
        ReadFile::new("src/b.rs", &b),
        ReadFile::new("src/c.rs", &c),
    ];
    let abridged = abridge(&b, &files, &[&b]).unwrap();
    assert!(abridged.files.is_empty());
}

fn compared_runs(file: &str, output: &[&str]) -> Vec<(usize, usize, usize)> {
    let file: Vec<_> = lines(file).into_iter().map(trim_cr).collect();
    let matches = |line: &str, at: usize| {
        let line = trim_cr(line);
        file.get(at).is_some_and(|expected| {
            line == *expected
                || numbered(line)
                    .is_some_and(|(number, text)| number == at + 1 && text == *expected)
        })
    };
    let mut runs = Vec::new();
    let mut start = 0;
    while let Some(line) = output.get(start) {
        let line = trim_cr(line);
        let numbered = numbered(line).and_then(|(number, _)| number.checked_sub(1));
        let equal = (0..file.len()).filter(|at| file[*at] == line);
        let best = numbered
            .into_iter()
            .chain(equal.take(MAX_ANCHORS))
            .map(|at| {
                let len = output[start..]
                    .iter()
                    .enumerate()
                    .take_while(|(offset, line)| matches(line, at + offset))
                    .count();
                (at, len)
            })
            .filter(|(_, len)| *len > 0)
            .max_by_key(|(_, len)| *len);
        if let Some((at, len)) = best {
            runs.push((start, at, len));
            start += len;
        } else {
            start += 1;
        }
    }
    runs
}

#[test]
fn the_index_finds_the_same_runs_as_comparing_lines() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |limit: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % u64::try_from(limit).unwrap()).unwrap()
    };
    let texts = ["", "}", "    a", "b", "3:b", "  2|}", "c\r"];
    for _ in 0..2_000 {
        let file: Vec<_> = (0..below(80)).map(|_| texts[below(texts.len())]).collect();
        let mut output: Vec<String> = Vec::new();
        while output.len() < 40 {
            let at = below(file.len() + 1);
            for (index, line) in file.iter().enumerate().skip(at).take(below(8)) {
                output.push(match below(6) {
                    0 => texts[below(texts.len())].to_owned(),
                    1 => format!("{}:{line}", index + 1),
                    2 => format!("  {}\t{line}", index + below(3)),
                    3 => format!("{line}\r"),
                    _ => (*line).to_owned(),
                });
            }
            output.push(texts[below(texts.len())].to_owned());
        }
        let file = file.join("\n");
        let output: Vec<_> = output.iter().map(String::as_str).collect();
        let index = FileIndex::new(&file);
        let runs: Vec<_> = index
            .runs(&output)
            .iter()
            .map(|run| (run.output, run.file, run.len))
            .collect();
        assert_eq!(runs, compared_runs(&file, &output), "{file:?} {output:?}");
        assert!(
            index.may_abridge(&output) || runs.iter().all(|(_, _, len)| *len < MIN_ABRIDGED_LINES),
            "{file:?} {output:?}"
        );
    }
}

#[test]
fn reread_gate_matches_whole_output_thresholds() {
    for ending in ["", "\n", "\r\n"] {
        for line_count in [3, 4, 5] {
            for size in [399, 400, 401] {
                let prefix = "界\r\n".repeat(line_count - 1);
                let padding = "x".repeat(size - prefix.len() - ending.len());
                let output = format!("{prefix}{padding}{ending}");
                let lines = lines(&output);
                assert_eq!(
                    could_contain_reread(&output),
                    large_enough(&lines, !ending.is_empty(), 0, lines.len())
                );
            }
        }
    }
}

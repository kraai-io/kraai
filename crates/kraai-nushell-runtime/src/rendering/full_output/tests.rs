use std::path::Path;

use kraai_script_protocol::CHANNEL_DISPLAY_LIMIT;

use super::{FullOutput, Limits, State, recover_output_file};

const LIMITS: Limits = Limits {
    total: 40_000,
    segment: 5_000,
};

async fn push(output: &mut FullOutput, bytes: &[u8], chunk: usize) {
    for chunk in bytes.chunks(chunk) {
        output.push(chunk).await;
    }
}

async fn save(path: &Path, limits: Limits, bytes: &[u8], chunk: usize) {
    let mut output = FullOutput::new(path.to_path_buf(), limits);
    push(&mut output, bytes, chunk).await;
    output.finish().await;
}

async fn stop_before_finishing(path: &Path, bytes: &[u8]) {
    let mut output = FullOutput::new(path.to_path_buf(), LIMITS);
    push(&mut output, bytes, 4096).await;
    if let State::Writing(spill) = &mut output.state {
        spill.close().await.unwrap();
    }
}

fn letters(len: usize) -> Vec<u8> {
    (0..len).map(|index| b'a' + (index % 26) as u8).collect()
}

fn notice(omitted: usize) -> String {
    format!("\n[kraai: {omitted} bytes omitted from the middle of this output]\n")
}

fn first_and_last_halves() -> (Vec<u8>, Vec<u8>) {
    let bytes = letters(100_000);
    let mut expected = bytes.get(..20_000).unwrap().to_vec();
    expected.extend(notice(55_000).bytes());
    expected.extend(bytes.get(75_000..).unwrap());
    (bytes, expected)
}

fn only_file(directory: &Path) -> Vec<String> {
    std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[tokio::test]
async fn output_the_model_sees_whole_writes_no_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("out.stdout");
    save(&path, LIMITS, &letters(CHANNEL_DISPLAY_LIMIT), 4096).await;
    assert!(!path.exists());
}

#[tokio::test]
async fn short_binary_output_still_gets_a_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("out.stdout");
    save(&path, LIMITS, b"\xff\xfe binary", 4096).await;
    assert_eq!(std::fs::read(&path).unwrap(), b"\xff\xfe binary");
}

#[tokio::test]
async fn output_within_the_limit_is_saved_whole() {
    let directory = tempfile::tempdir().unwrap();
    for (name, len) in [("short", CHANNEL_DISPLAY_LIMIT + 1), ("past_head", 38_000)] {
        let path = directory.path().join(name);
        let bytes = letters(len);
        save(&path, LIMITS, &bytes, 4096).await;
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{name}");
    }
}

#[tokio::test]
async fn output_that_fits_in_the_head_needs_no_checkpoint() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("out.stdout");
    std::fs::create_dir(super::progress_path(&path)).unwrap();
    let bytes = letters(CHANNEL_DISPLAY_LIMIT + 1);
    save(&path, LIMITS, &bytes, 4096).await;
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[tokio::test]
async fn output_past_the_limit_keeps_its_first_and_last_halves() {
    let directory = tempfile::tempdir().unwrap();
    let (bytes, expected) = first_and_last_halves();
    for chunk in [1, 4096, 7_000, bytes.len()] {
        let path = directory.path().join(format!("out-{chunk}"));
        save(&path, LIMITS, &bytes, chunk).await;
        assert_eq!(std::fs::read(&path).unwrap(), expected, "chunk {chunk}");
    }
    assert_eq!(only_file(directory.path()).len(), 4);
}

#[tokio::test]
async fn cut_points_keep_the_file_valid_utf8() {
    let directory = tempfile::tempdir().unwrap();
    let text = "🦀".repeat(25_000);
    let limits = Limits {
        total: 40_002,
        segment: 5_000,
    };
    for chunk in [1, 4093, text.len()] {
        let path = directory.path().join(format!("out-{chunk}"));
        save(&path, limits, text.as_bytes(), chunk).await;
        let saved = String::from_utf8(std::fs::read(&path).unwrap()).unwrap();
        let (head, tail) = saved.split_once('\n').unwrap();
        assert_eq!(head, "🦀".repeat(5_001));
        let tail = tail.split_once("output]\n").unwrap().1;
        assert!(tail.chars().all(|character| character == '🦀'));
        assert!(tail.len() > 15_000, "chunk {chunk}");
        let omitted = text.len() - head.len() - tail.len();
        assert!(saved.contains(&notice(omitted)), "chunk {chunk}");
    }
}

#[tokio::test]
async fn an_existing_file_is_left_alone() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("out.stdout");
    std::fs::write(&path, b"kept").unwrap();
    save(&path, LIMITS, &letters(CHANNEL_DISPLAY_LIMIT * 2), 4096).await;
    assert_eq!(std::fs::read(&path).unwrap(), b"kept");
}

#[tokio::test]
async fn recovery_finishes_the_file_of_a_run_that_stopped() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("out.stdout");
    let (bytes, expected) = first_and_last_halves();
    stop_before_finishing(&path, &bytes).await;
    assert!(only_file(directory.path()).len() > 1);

    assert_eq!(recover_output_file(&path).await, Some(100_000));
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    assert_eq!(only_file(directory.path()), ["out.stdout"]);
}

#[tokio::test]
async fn an_interrupted_stitch_resumes_without_repeating_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("out.stdout");
    let (bytes, expected) = first_and_last_halves();
    stop_before_finishing(&path, &bytes).await;
    let mut partial = std::fs::read(&path).unwrap();
    partial.extend_from_slice(b"half-copied segment");
    std::fs::write(&path, partial).unwrap();
    std::fs::write(super::tail_prefix(&path), "20000 20000").unwrap();

    assert_eq!(recover_output_file(&path).await, Some(100_000));
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    assert_eq!(only_file(directory.path()), ["out.stdout"]);
}

#[tokio::test]
async fn recovery_without_a_file_reports_nothing() {
    let directory = tempfile::tempdir().unwrap();
    assert_eq!(
        recover_output_file(&directory.path().join("missing")).await,
        None
    );
}

#[tokio::test]
async fn a_stitch_that_fails_leaves_a_checkpoint_to_resume_from() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("out.stdout");
    let (bytes, expected) = first_and_last_halves();
    stop_before_finishing(&path, &bytes).await;
    let segments = super::segments::list(&super::tail_prefix(&path))
        .await
        .unwrap();
    let (_, unreadable) = segments.first().unwrap();
    let kept = std::fs::read(unreadable).unwrap();
    std::fs::remove_file(unreadable).unwrap();
    std::fs::create_dir(unreadable).unwrap();

    assert_eq!(recover_output_file(&path).await, None);
    assert_eq!(
        std::fs::read_to_string(super::tail_prefix(&path)).unwrap(),
        "20000 20000"
    );

    std::fs::remove_dir(unreadable).unwrap();
    std::fs::write(unreadable, kept).unwrap();
    assert_eq!(recover_output_file(&path).await, Some(100_000));
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    assert_eq!(only_file(directory.path()), ["out.stdout"]);
}

use std::path::Path;

use super::super::full_output::Limits;
use super::super::{OutputValue, toon};
use super::Rows;

const SMALL: Limits = Limits {
    total: 40_000,
    segment: 5_000,
};

fn record(index: usize) -> OutputValue {
    OutputValue::Record(vec![
        ("index".into(), OutputValue::Int(index as i64)),
        ("name".into(), OutputValue::Text(format!("row-{index}"))),
    ])
}

async fn render(path: &Path, limits: Limits, items: &[OutputValue]) -> String {
    let mut rows = Rows::new(path.to_path_buf(), limits);
    for item in items {
        rows.push(item).await;
    }
    let mut rendering = rows.render().await;
    let mut out = String::new();
    while let Some(chunk) = rendering.next_chunk().await {
        out.push_str(&chunk);
    }
    out
}

fn files(directory: &Path) -> usize {
    std::fs::read_dir(directory).unwrap().count()
}

#[tokio::test]
async fn streamed_lists_render_like_whole_lists() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("run.stdout.list.1");
    let table: Vec<_> = (0..3_000).map(record).collect();
    let mut mixed = table.clone();
    mixed.push(OutputValue::Text("not a row".into()));
    let nested = vec![
        OutputValue::List(vec![OutputValue::Int(1)]),
        OutputValue::Record(Vec::new()),
    ];
    for items in [
        Vec::new(),
        vec![OutputValue::Int(1), OutputValue::Text("two".into())],
        (0..100)
            .map(|_| OutputValue::Text("long".repeat(10)))
            .collect(),
        table,
        mixed,
        nested,
    ] {
        assert_eq!(
            render(&path, Limits::default(), &items).await,
            toon::render(&OutputValue::List(items))
        );
        assert_eq!(files(directory.path()), 0);
    }
}

#[tokio::test]
async fn long_lists_keep_their_first_and_last_rows() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("run.stdout.list.1");
    let items: Vec<_> = (0..20_000).map(record).collect();
    let rendered = render(&path, SMALL, &items).await;

    let mut lines = rendered.lines();
    assert_eq!(lines.next(), Some("[20000]{index,name}:"));
    let rows: Vec<&str> = lines.collect();
    assert_eq!(rows.first(), Some(&"  0,row-0"));
    assert_eq!(rows.last(), Some(&"  19999,row-19999"));
    let notice = rows
        .iter()
        .position(|row| row.contains("rows omitted"))
        .unwrap();
    let omitted: usize = rows[notice]
        .trim_start()
        .strip_prefix("[kraai: ")
        .and_then(|rest| rest.split_once(' '))
        .and_then(|(count, _)| count.parse().ok())
        .unwrap();
    assert_eq!(rows.len() - 1 + omitted, 20_000);
    let next: usize = rows[notice + 1]
        .trim_start()
        .split_once(',')
        .and_then(|(index, _)| index.parse().ok())
        .unwrap();
    assert_eq!(next, notice + omitted);
    assert_eq!(files(directory.path()), 0);
}

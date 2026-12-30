use std::fs;
use std::path::Path;
use std::time::Instant;

use baseline_perf::section_async;
use color_eyre::eyre::{Result, ensure};
use kraai_runtime::{RuntimeHandle, RuntimeStartupState, SessionActivity};
use kraai_test_support::hang_guard;
use kraai_types::{MessageId, MessageStatus, SessionId};
use serde_json::{Value, json};

use crate::fixtures::{self, model, runtime};

#[tokio::test]
async fn session_churn() -> Result<()> {
    run(32, 16).await
}

#[tokio::test]
#[ignore = "4096 shared server turns, run alone with --release --ignored --nocapture"]
async fn sustained_session_churn() -> Result<()> {
    run(4096, 512).await
}

async fn run(cycles: usize, interval: usize) -> Result<()> {
    let root = fixtures::directory()?;
    let replies = (0..=cycles)
        .map(|index| model::Reply::Text(format!("reply {index}")))
        .collect();
    let server = model::ModelServer::start(replies)?;
    runtime::prepare(root.path(), &server.url)?;
    exercise(root.path(), cycles, interval).await?;
    let requests = server.arrivals().await.len();
    ensure!(
        requests == cycles + 1,
        "Unexpected model request count: {requests}"
    );
    Ok(())
}

async fn connect(directory: &Path) -> Result<RuntimeHandle> {
    let handle = kraai_perf::client(directory)
        .connect_shared_on(&tokio::runtime::Handle::current(), runtime::PROGRAM.into());
    let startup = hang_guard(handle.wait_for_startup()).await??;
    ensure!(
        startup == RuntimeStartupState::ready(),
        "Startup failed: {startup:?}"
    );
    Ok(handle)
}

async fn exercise(directory: &Path, cycles: usize, interval: usize) -> Result<()> {
    let foreground = connect(directory).await?;
    let pid_file = kraai_perf::storage(directory).join("shared-runtime/pid");
    let server_pid = || -> Result<u32> { Ok(fs::read_to_string(&pid_file)?.trim().parse()?) };
    let pid = server_pid()?;
    ensure!(
        pid != 0 && pid != std::process::id(),
        "Invalid server PID: {pid}"
    );
    let worker = connect(directory).await?;
    let anchor = hang_guard(runtime::create_session(&foreground, directory)).await??;
    runtime::run_turn(&foreground, &anchor).await?;
    for closed in (0..=cycles).step_by(interval) {
        let mut turns = Vec::with_capacity(interval);
        if closed != 0 {
            section_async(async {
                for number in closed - interval + 1..=closed {
                    let (id, elapsed) = hang_guard(cycle(&worker, directory, number)).await??;
                    turns.push(elapsed);
                    if number == closed {
                        hang_guard(snapshot(&foreground, &id, number)).await??;
                    }
                }
                color_eyre::eyre::Ok(())
            })
            .await?;
        }
        let mut snapshots = Vec::with_capacity(32);
        for _ in 0..32 {
            snapshots.push(hang_guard(snapshot(&foreground, &anchor, 0)).await??);
        }
        ensure!(server_pid()? == pid, "Server changed after {closed} closes");
        let row = json!({
            "closed_sessions":closed, "server_pid":pid, "server":resources(pid)?,
            "turn_us":latencies(turns), "foreground_snapshot_us":latencies(snapshots),
        });
        println!("{row}");
    }
    hang_guard(foreground.close_session(anchor)).await??;
    hang_guard(runtime::shutdown(worker)).await??;
    hang_guard(runtime::shutdown(foreground)).await??;
    ensure!(!pid_file.try_exists()?, "Server did not shut down");
    Ok(())
}

async fn cycle(
    handle: &RuntimeHandle,
    directory: &Path,
    number: usize,
) -> Result<(SessionId, u128)> {
    let id = runtime::create_session(handle, directory).await?;
    ensure!(handle.load_session(id.clone()).await?, "Cannot open {id}");
    let start = Instant::now();
    runtime::run_turn(handle, &id).await?;
    let elapsed = start.elapsed().as_micros();
    snapshot(handle, &id, number).await?;
    handle.close_session(id.clone()).await?;
    Ok((id, elapsed))
}

async fn snapshot(handle: &RuntimeHandle, id: &SessionId, number: usize) -> Result<u128> {
    let start = Instant::now();
    let snapshot = handle.get_session_snapshot(id.clone()).await?;
    let elapsed = start.elapsed().as_micros();
    let tip = snapshot.session.tip_id.map(MessageId::new);
    ensure!(
        snapshot.session.id == *id
            && !snapshot.read_only
            && !snapshot.session.is_running
            && snapshot.activity == SessionActivity::Idle
            && tip
                .as_ref()
                .and_then(|tip| snapshot.history.get(tip))
                .is_some_and(|message| {
                    message.status == MessageStatus::Complete
                        && message.content.display_text() == format!("reply {number}")
                }),
        "Invalid snapshot for session {id} after turn {number}"
    );
    Ok(elapsed)
}

fn latencies(mut samples: Vec<u128>) -> Value {
    if samples.is_empty() {
        return Value::Null;
    }
    samples.sort_unstable();
    let n = samples.len();
    json!({
        "n": n, "p50": samples[n.div_ceil(2) - 1],
        "p95": samples[(n * 95).div_ceil(100) - 1], "max": samples.last(),
    })
}

#[cfg(target_os = "linux")]
fn resources(pid: u32) -> Result<Value> {
    use color_eyre::eyre::OptionExt;

    fn field(data: &str, name: &str) -> Result<u64> {
        Ok(data
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| value.split_whitespace().next())
            .ok_or_eyre("Missing process measurement")?
            .parse()?)
    }

    let process = std::path::PathBuf::from(format!("/proc/{pid}"));
    let status = fs::read_to_string(process.join("status"))?;
    ensure!(
        field(&status, "PPid:")? == u64::from(std::process::id()),
        "Unexpected server parent"
    );
    let fds = fs::read_dir(process.join("fd"))?
        .try_fold(0_usize, |count, entry| entry.map(|_| count + 1))?;
    let mut result = json!({
        "threads":field(&status, "Threads:")?, "fds":fds,
        "rss_kib":field(&status, "VmRSS:")?, "pss_kib":null, "private_kib":null,
    });
    match fs::read_to_string(process.join("smaps_rollup")) {
        Ok(data) => {
            result["rss_kib"] = field(&data, "Rss:")?.into();
            result["pss_kib"] = field(&data, "Pss:")?.into();
            result["private_kib"] =
                (field(&data, "Private_Clean:")? + field(&data, "Private_Dirty:")?).into();
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
            ) =>
        {
            result["smaps_rollup_error"] = error.to_string().into();
        }
        Err(error) => return Err(error.into()),
    }
    Ok(result)
}

#[cfg(not(target_os = "linux"))]
fn resources(_pid: u32) -> Result<Value> {
    Ok(Value::Null)
}

#[tokio::test]
#[ignore = "revisits 256 branches with 512 older messages and a full recent page"]
async fn long_history_churn() -> Result<()> {
    use crate::fixtures::history;
    use color_eyre::eyre::OptionExt;
    use kraai_agent::SNAPSHOT_HISTORY_LIMIT;
    use kraai_persistence::{Persistence, SessionMeta, SessionStore};
    use kraai_types::{MessageGeneration, ModelId, ProviderId, TokenUsage};

    let root = fixtures::directory()?;
    let directory = root.path();
    let server = model::ModelServer::start(Vec::new())?;
    runtime::prepare(directory, &server.url)?;
    let generation = MessageGeneration {
        provider_id: ProviderId::new(model::PROVIDER),
        model_id: ModelId::new(model::MODEL),
        options: Default::default(),
        max_context: Some(100_000),
        usage: Some(TokenUsage {
            input_tokens: 8192,
            total_tokens: 8256,
            output_tokens: 64,
            ..Default::default()
        }),
        request_digest: None,
    };
    let seed = history::store(
        directory,
        (0..512).map(|i| history::content(i, 256)).collect(),
        Some(&generation),
    )
    .await?;
    let db = Persistence::open(&history::database(directory)).await?;
    let base = db.sessions().get(&seed).await?.ok_or_eyre("Missing seed")?;
    let recent = (0..SNAPSHOT_HISTORY_LIMIT)
        .map(|i| history::content(i, 256))
        .collect();
    let appended = db
        .conversations()
        .append_messages(
            &seed,
            base.tip_id.as_ref(),
            history::new_messages(recent, None),
            None,
            None,
        )
        .await?;
    let tip = appended
        .messages
        .last()
        .ok_or_eyre("Missing recent page")?
        .id
        .clone();
    let mut branches = Vec::new();
    for i in 0..256 {
        let id = SessionId::new(format!("branch-{i}"));
        db.sessions()
            .save(&SessionMeta {
                revision: 0,
                id: id.clone(),
                tip_id: Some(tip.clone()),
                ..base.clone()
            })
            .await?;
        branches.push(id);
    }
    drop(db);
    let handle = connect(directory).await?;
    let pid = fs::read_to_string(kraai_perf::storage(directory).join("shared-runtime/pid"))?
        .trim()
        .parse()?;
    for pass in 1..=2 {
        for (batch, ids) in branches.chunks(32).enumerate() {
            let mut times = Vec::new();
            for id in ids {
                let start = Instant::now();
                let snapshot = hang_guard(handle.get_session_snapshot(id.clone())).await??;
                times.push(start.elapsed().as_micros());
                ensure!(
                    snapshot.session.id == *id
                        && snapshot.history.contains_key(&tip)
                        && snapshot.older_history == base.tip_id
                        && snapshot
                            .context_usage
                            .is_some_and(|usage| usage.usage.total_tokens == 8256),
                    "Wrong history or older usage on {id}"
                );
                hang_guard(handle.close_session(id.clone())).await??;
            }
            println!(
                "{}",
                json!({"pass":pass, "branches":32*(batch+1), "snapshot_us":latencies(times), "server":resources(pid)?})
            );
        }
    }
    hang_guard(runtime::shutdown(handle)).await??;
    Ok(())
}

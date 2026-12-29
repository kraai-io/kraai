use std::collections::BTreeMap;
use std::fs;
use std::time::{Duration, Instant};

use super::*;

#[cfg(target_os = "linux")]
mod after_idle;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "launches up to 128 ACP processes, run alone with --ignored --nocapture"]
async fn process_sweep() -> Result<()> {
    for count in [1, 4, 8, 16, 32, 64, 128] {
        measure(count, Layout::SharedDatabase, model::DELTA_BYTES).await?;
        measure(count, Layout::SharedServer, model::DELTA_BYTES).await?;
        if count == 128 {
            measure(count, Layout::SharedDatabase, 2048).await?;
            measure(count, Layout::SharedServer, 2048).await?;
        }
        if count > 1 {
            measure(count, Layout::SeparateDatabases, model::DELTA_BYTES).await?;
            measure(count, Layout::OneRuntime, model::DELTA_BYTES).await?;
            measure(count, Layout::OneSharedClient, model::DELTA_BYTES).await?;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "launches up to 512 ACP processes and needs at least 2048 file descriptors"]
async fn high_concurrency() -> Result<()> {
    for count in [256, 512] {
        for layout in [
            Layout::SharedServer,
            Layout::SocketClients,
            Layout::OneSharedClient,
            Layout::SeparateDatabases,
        ] {
            measure(count, layout, model::DELTA_BYTES).await?;
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "runs up to 2048 concurrent sessions over 16 ACP connections"]
async fn pooled_sessions() -> Result<()> {
    for count in [1024, 2048] {
        measure(count, Layout::PooledClients, model::DELTA_BYTES).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires kraai-acp from this build on PATH, measures 128 packaged frontends"]
async fn packaged_frontends() -> Result<()> {
    const COUNT: usize = 128;
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = runtime::workspace(directory);
    let (reply, server) = model_fixture(COUNT, model::DELTA_BYTES)?;
    runtime::prepare(directory, &server.url)?;
    let layout = Layout::SharedServer;
    let launcher = hang_guard(Agent::start(directory, &workspace, layout, None)).await??;
    let pid = layout.server_pid(directory, std::slice::from_ref(&launcher))?;
    let start = Instant::now();
    let mut agents = hang_guard(try_join_all((0..COUNT).map(|_| {
        let mut command = Command::new("kraai-acp");
        command
            .arg("--provider-config")
            .arg(kraai_perf::provider_config(directory))
            .arg("--storage-root")
            .arg(kraai_perf::storage(directory))
            .args([
                "--provider",
                model::PROVIDER,
                "--model",
                model::MODEL,
                "--agent-profile",
                kraai_perf::PROFILE,
            ])
            .env("KRAAI_MCP_CONFIG", directory.join("mcp.toml"))
            .env("HOME", kraai_perf::home(directory))
            .current_dir(&workspace)
            .kill_on_drop(true);
        Agent::launch(command, &workspace, true)
    })))
    .await??;
    let startup = start.elapsed();
    for round in 0..ROUNDS {
        let responses = hang_guard(try_join_all(
            agents.iter_mut().map(|agent| agent.prompt(round)),
        ))
        .await??;
        ensure!(
            responses.iter().all(|text| text == &reply),
            "Incomplete reply"
        );
    }
    let idle = idle(&agents, pid).await?;
    ensure!(
        layout.server_pid(directory, &agents)? == pid,
        "Server changed"
    );
    ensure!(
        server.arrivals().await.len() == COUNT * ROUNDS,
        "Wrong request count"
    );
    hang_guard(try_join_all(agents.into_iter().map(Agent::stop))).await??;
    hang_guard(launcher.stop()).await??;
    println!(
        "{}",
        json!({"frontends": COUNT, "startup_ms": startup.as_millis(), "idle": idle})
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_runtime() -> Result<()> {
    const COUNT: usize = 128;
    let root = fixtures::directory()?;
    let directory = root.path();
    let (reply, server) = model_fixture(COUNT, model::DELTA_BYTES)?;
    runtime::prepare(directory, &server.url)?;
    let handle = runtime::start(directory).await?;
    let mut sessions = Vec::with_capacity(COUNT);
    for _ in 0..COUNT {
        sessions.push(runtime::create_session(&handle, directory).await?);
    }
    let mut turns = Vec::with_capacity(COUNT * ROUNDS);
    let mut elapsed = Duration::ZERO;
    for _ in 0..ROUNDS {
        let start = Instant::now();
        let durations = section_async(try_join_all(sessions.iter().map(|session| async {
            runtime::run_turn(&handle, session).await?;
            color_eyre::eyre::Ok(start.elapsed().as_micros())
        })))
        .await?;
        elapsed += start.elapsed();
        turns.extend(durations);
    }
    for session in &sessions {
        let messages = runtime::latest_messages(&handle, session).await?;
        let completed = messages
            .iter()
            .filter(|message| {
                message.status == kraai_types::MessageStatus::Complete
                    && message.content.display_text() == reply
            })
            .count();
        ensure!(
            completed == ROUNDS,
            "Incomplete stored replies for {session}"
        );
    }
    ensure!(
        server.prompts().await.len() == COUNT * ROUNDS,
        "Unexpected request count"
    );
    runtime::shutdown(handle).await?;
    println!(
        "{}",
        json!({
            "agents":COUNT, "turn_wall_ms":elapsed.as_millis(), "turn_us":distribution(turns),
        })
    );
    Ok(())
}

async fn measure(count: usize, layout: Layout, chunk_size: usize) -> Result<()> {
    let shared = layout != Layout::SeparateDatabases;
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = directory.join("work");
    fs::create_dir(&workspace)?;
    let (reply, server) = model_fixture(count, chunk_size)?;
    let homes = layout.prepare(directory, count, &server.url)?;
    let frontends = homes.len();
    let writers = if layout.shared_server() { 1 } else { frontends };
    let logs: Vec<_> = (0..writers)
        .map(|index| directory.join(format!("writes-{index}")))
        .collect();
    let started = Instant::now();
    let mut agents =
        hang_guard(try_join_all(homes.iter().zip(logs.iter().cycle()).map(
            |(home, log)| Agent::start(home, &workspace, layout, Some(log)),
        )))
        .await??;
    let sessions = if layout.multiplexed() {
        hang_guard(try_join_all(agents.iter_mut().enumerate().map(
            |(i, agent)| {
                super::mixed::open_sessions(
                    agent,
                    &workspace,
                    count / frontends + usize::from(i < count % frontends),
                )
            },
        )))
        .await??
    } else {
        Vec::new()
    };
    let startup = started.elapsed();
    let server_pid = layout.server_pid(&homes[0], &agents)?;
    let mut turns = Vec::with_capacity(count * ROUNDS);
    let mut first_text = Vec::with_capacity(count * ROUNDS);
    let mut after_first = Vec::with_capacity(count * ROUNDS);
    let mut rounds = Vec::with_capacity(ROUNDS);
    let mut elapsed = Duration::ZERO;
    let starts = logs
        .iter()
        .map(|path| fs::metadata(path).map(|m| m.len()))
        .collect::<std::io::Result<Vec<_>>>()?;
    for round in 0..ROUNDS {
        let start = Instant::now();
        rounds.push(start);
        let responses = if layout.multiplexed() {
            hang_guard(try_join_all(
                agents
                    .iter_mut()
                    .zip(&sessions)
                    .map(|(agent, ids)| multiplex(agent, ids, round, start)),
            ))
            .await??
            .into_iter()
            .flatten()
            .collect()
        } else {
            hang_guard(try_join_all(agents.iter_mut().map(|agent| async move {
                let text = agent.prompt(round).await?;
                let first = agent
                    .first_text
                    .ok_or_eyre("Missing first text")?
                    .duration_since(start);
                color_eyre::eyre::Ok((text, first, start.elapsed()))
            })))
            .await??
        };
        elapsed += start.elapsed();
        for (text, first, took) in responses {
            first_text.push(first.as_micros());
            after_first.push(took.saturating_sub(first).as_micros());
            ensure!(text == reply, "Incomplete streamed reply");
            turns.push(took.as_micros());
        }
    }
    let arrivals = server.arrivals().await;
    ensure!(
        arrivals.len() == count * ROUNDS,
        "Unexpected model request count"
    );
    let mut to_model = Vec::with_capacity(arrivals.len());
    for (round, start) in arrivals.chunks_exact(count).zip(rounds) {
        for received in round {
            to_model.push(received.duration_since(start).as_micros());
        }
    }
    let mut queued = Vec::new();
    let mut waits = Vec::new();
    let mut held = Vec::new();
    let mut job_times = BTreeMap::<String, Vec<u128>>::new();
    let mut group_sizes = Vec::new();
    let mut by_operation = BTreeMap::<String, (usize, u128, u128)>::new();
    for (path, offset) in logs.iter().zip(starts) {
        let log = fs::read_to_string(path)?;
        for line in log[usize::try_from(offset)?..].lines() {
            if let Some(wait) = line.trim().strip_prefix("queue\t") {
                let mut fields = wait.splitn(4, '\t');
                queued.push(
                    fields
                        .next()
                        .ok_or_eyre("Missing queue time")?
                        .parse::<u128>()?,
                );
                if let Some(duration) = fields.next() {
                    let size = fields
                        .next()
                        .ok_or_eyre("Missing group size")?
                        .parse::<u128>()?;
                    let task = fields
                        .next()
                        .ok_or_eyre("Missing write operation")?
                        .trim_end_matches("::{{closure}}");
                    group_sizes.push(size);
                    job_times
                        .entry(task.to_owned())
                        .or_default()
                        .push(duration.parse()?);
                }
                continue;
            }
            let mut fields = line.trim().splitn(3, '\t');
            let wait = fields
                .next()
                .ok_or_eyre("Missing lock wait")?
                .parse::<u128>()?;
            let duration = fields
                .next()
                .ok_or_eyre("Missing transaction duration")?
                .parse::<u128>()?;
            let op = fields
                .next()
                .ok_or_eyre("Missing operation")?
                .trim_end_matches("::{{closure}}");
            let totals = by_operation.entry(op.to_owned()).or_default();
            totals.0 += 1;
            totals.1 += wait;
            totals.2 += duration;
            waits.push(wait);
            held.push(duration);
        }
    }
    ensure!(
        !waits.is_empty() && queued.len() >= turns.len(),
        "Missing database write measurements"
    );
    ensure!(!group_sizes.is_empty(), "Missing writer job timings");
    let jobs: BTreeMap<_, _> = job_times
        .into_iter()
        .map(|(name, times)| {
            let total_ns = times.iter().sum::<u128>();
            (
                name,
                json!({"total_ns": total_ns, "duration_ns": distribution(times)}),
            )
        })
        .collect();
    let idle = idle(&agents, server_pid).await?;
    ensure!(
        layout.server_pid(&homes[0], &agents)? == server_pid,
        "Shared server changed during measurement"
    );
    let row = json!({
        "layout":layout, "idle":idle, "delta_bytes":chunk_size,
        "to_model_us":distribution(to_model), "first_text_us":distribution(first_text),
        "after_first_text_us":distribution(after_first),
        "agents":count, "frontends":frontends, "server_pid":server_pid,
        "processes":frontends + usize::from(server_pid.is_some()),
        "shared":shared, "startup_ms":startup.as_millis(),
        "turn_wall_ms":elapsed.as_millis(), "turn_us":distribution(turns),
        "writer_queue_us":distribution(queued), "sqlite_wait_us":distribution(waits), "transaction_us":distribution(held),
        "writes_count_wait_us_transaction_us":by_operation,
        "writer_operations":jobs, "group_size_per_job":distribution(group_sizes),
    });
    hang_guard(try_join_all(agents.into_iter().map(Agent::stop))).await??;
    println!("{row}");
    Ok(())
}

pub(super) async fn multiplex(
    agent: &mut Agent,
    sessions: &[String],
    round: usize,
    start: Instant,
) -> Result<Vec<(String, Duration, Duration)>> {
    let mut active = BTreeMap::new();
    let mut pending = BTreeMap::new();
    for (index, session) in sessions.iter().enumerate() {
        let id = (round + 1) * sessions.len() + index + 1;
        active.insert(session.as_str(), (String::new(), None));
        pending.insert(id, session.as_str());
        agent.send(id, "session/prompt", json!({
            "sessionId":session, "prompt":[{"type":"text","text":format!("Run round {round}")}]
        })).await?;
    }
    let mut results = Vec::new();
    while !pending.is_empty() {
        let message = agent.receive().await?;
        if let Some(id) = message["id"].as_u64() {
            ensure!(
                message["result"]["stopReason"] == "end_turn",
                "ACP turn failed: {message}"
            );
            let session = pending
                .remove(&usize::try_from(id)?)
                .ok_or_eyre("Unknown request ID")?;
            let (text, first) = active.remove(session).ok_or_eyre("Unknown session")?;
            results.push((
                text,
                first.ok_or_eyre("Missing first text")?,
                start.elapsed(),
            ));
        } else if let Some(chunk) = message_text(&message)? {
            let id = message["params"]["sessionId"]
                .as_str()
                .ok_or_eyre("Missing session ID")?;
            let (text, first) = active.get_mut(id).ok_or_eyre("Unexpected stream")?;
            if !chunk.is_empty() {
                first.get_or_insert_with(|| start.elapsed());
            }
            text.push_str(chunk);
        }
    }
    Ok(results)
}

pub(super) fn distribution(mut values: Vec<u128>) -> Value {
    values.sort_unstable();
    let percentile = |p: usize| values[(values.len() * p).div_ceil(100) - 1];
    json!({"n":values.len(),"p50":percentile(50),"p95":percentile(95),"p99":percentile(99),"max":values.last()})
}

#[cfg(target_os = "linux")]
pub(super) fn proc_value(data: &str, field: &str) -> Result<u64> {
    Ok(data
        .lines()
        .find_map(|line| line.strip_prefix(field))
        .and_then(|value| value.split_whitespace().next())
        .ok_or_eyre("Missing process measurement")?
        .parse()?)
}

#[cfg(target_os = "linux")]
async fn idle(agents: &[Agent], server_pid: Option<u32>) -> Result<Value> {
    let frontends = agents
        .iter()
        .map(|agent| agent.child.id().ok_or_eyre("ACP exited during measurement"))
        .collect::<Result<Vec<_>>>()?;
    let mut rss_kib = 0_u64;
    let mut rss_anon_kib = 0_u64;
    let mut private_kib = 0_u64;
    let mut pss_kib = 0_u64;
    let mut anonymous_kib = 0_u64;
    let mut rollup_error = None;
    let mut tasks = Vec::new();
    let mut client_threads = BTreeMap::<String, usize>::new();
    let mut server_threads = BTreeMap::<String, usize>::new();
    let mut server_pss = 0;
    let mut server_anon = 0;
    for pid in frontends.iter().copied().chain(server_pid) {
        let is_server = Some(pid) == server_pid;
        let pid = pid.to_string();
        let process = PathBuf::from(format!("/proc/{pid}"));
        let status = fs::read_to_string(process.join("status"))?;
        rss_kib += proc_value(&status, "VmRSS:")?;
        rss_anon_kib += proc_value(&status, "RssAnon:")?;
        if rollup_error.is_none() {
            let path = process.join("smaps_rollup");
            match fs::read_to_string(&path) {
                Ok(data) => {
                    private_kib +=
                        proc_value(&data, "Private_Clean:")? + proc_value(&data, "Private_Dirty:")?;
                    let pss = proc_value(&data, "Pss:")?;
                    let anonymous = proc_value(&data, "Anonymous:")?;
                    pss_kib += pss;
                    anonymous_kib += anonymous;
                    if is_server {
                        server_pss = pss;
                        server_anon = anonymous;
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
                    ) =>
                {
                    rollup_error = Some(format!("{}: {error}", path.display()));
                }
                Err(error) => return Err(error.into()),
            }
        }
        for entry in fs::read_dir(process.join("task"))? {
            let task = entry?.path();
            let name = match fs::read_to_string(task.join("comm")) {
                Ok(name) => name,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let threads = if is_server {
                &mut server_threads
            } else {
                &mut client_threads
            };
            let key = if task.file_name().is_some_and(|id| id == pid.as_str()) {
                "main"
            } else {
                name.trim()
                    .trim_end_matches(|c: char| c.is_ascii_digit())
                    .trim_end_matches('-')
            };
            *threads.entry(key.to_owned()).or_default() += 1;
            tasks.push(task.join("schedstat"));
        }
    }
    let cpu = || -> Result<Vec<u64>> {
        tasks
            .iter()
            .map(|path| {
                let data = match fs::read_to_string(path) {
                    Ok(data) => data,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
                    Err(e) => return Err(e.into()),
                };
                Ok(data
                    .split_whitespace()
                    .next()
                    .ok_or_eyre("Missing CPU usage")?
                    .parse()?)
            })
            .collect()
    };
    let before = cpu()?;
    let started = Instant::now();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let after = cpu()?;
    let cpu_ns: u64 = after
        .iter()
        .zip(before)
        .map(|(end, start)| end.saturating_sub(start))
        .sum();
    let wall_ms = started.elapsed().as_millis();
    let after_idle = after_idle::snapshot(&frontends, server_pid);
    Ok(json!({
        "wall_ms":wall_ms, "cpu_us":cpu_ns / 1000, "threads":tasks.len(),
        "after_idle":after_idle,
        "rss_kib":rss_kib, "rss_anon_kib":rss_anon_kib,
        "private_kib":rollup_error.is_none().then_some(private_kib),
        "pss_kib":rollup_error.is_none().then_some(pss_kib),
        "anonymous_kib":rollup_error.is_none().then_some(anonymous_kib),
        "frontend_threads":client_threads, "server_threads":server_threads,
        "frontend_pss_kib":rollup_error.is_none().then_some(pss_kib - server_pss),
        "server_pss_kib":(rollup_error.is_none() && server_pid.is_some()).then_some(server_pss),
        "frontend_anonymous_kib":rollup_error.is_none().then_some(anonymous_kib - server_anon),
        "server_anonymous_kib":(rollup_error.is_none() && server_pid.is_some()).then_some(server_anon),
        "smaps_rollup_error":rollup_error,
    }))
}

#[cfg(not(target_os = "linux"))]
fn idle(_agents: &[Agent], _server_pid: Option<u32>) -> std::future::Ready<Result<Value>> {
    std::future::ready(Ok(Value::Null))
}

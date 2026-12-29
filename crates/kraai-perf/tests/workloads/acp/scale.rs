use std::collections::BTreeMap;
use std::fs;
use std::time::{Duration, Instant};

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "launches up to 128 ACP processes, run alone with --ignored --nocapture"]
async fn process_sweep() -> Result<()> {
    for count in [1, 4, 8, 16, 32, 64, 128] {
        measure(count, true).await?;
        if count > 1 {
            measure(count, false).await?;
        }
    }
    Ok(())
}

async fn measure(count: usize, shared: bool) -> Result<()> {
    let root = fixtures::directory()?;
    let directory = root.path();
    let workspace = directory.join("work");
    fs::create_dir(&workspace)?;
    let reply = "A fixed model reply.\n".repeat(768);
    let replies = (0..count * ROUNDS)
        .map(|_| Reply::Text(reply.clone()))
        .collect();
    let server = ModelServer::start(replies).await?;
    let homes: Vec<_> = (0..count)
        .map(|index| directory.join(if shared { 0 } else { index }.to_string()))
        .collect();
    for home in homes.iter().take(if shared { 1 } else { count }) {
        runtime::prepare(home, &server.url)?;
    }
    let logs: Vec<_> = (0..count)
        .map(|index| directory.join(format!("writes-{index}")))
        .collect();
    let started = Instant::now();
    let mut agents = hang_guard(try_join_all(
        homes
            .iter()
            .zip(&logs)
            .map(|(home, log)| Agent::start(home, &workspace, Some(log))),
    ))
    .await??;
    let startup = started.elapsed();
    let mut turns = Vec::with_capacity(count * ROUNDS);
    let mut elapsed = Duration::ZERO;
    let starts = logs
        .iter()
        .map(|path| fs::metadata(path).map(|m| m.len()))
        .collect::<std::io::Result<Vec<_>>>()?;
    for round in 0..ROUNDS {
        let start = Instant::now();
        let responses = hang_guard(try_join_all(agents.iter_mut().map(|agent| async move {
            let text = agent.prompt(round).await?;
            color_eyre::eyre::Ok((text, start.elapsed()))
        })))
        .await??;
        elapsed += start.elapsed();
        for (text, took) in responses {
            ensure!(text == reply, "Incomplete streamed reply");
            turns.push(took.as_micros());
        }
    }
    let mut waits = Vec::new();
    let mut held = Vec::new();
    let mut by_operation = BTreeMap::<String, (usize, u128, u128)>::new();
    for (path, offset) in logs.iter().zip(starts) {
        let log = fs::read_to_string(path)?;
        for line in log[usize::try_from(offset)?..].lines() {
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
        waits.len() >= turns.len(),
        "Missing database write measurements"
    );
    let idle = if shared {
        idle(&agents).await?
    } else {
        Value::Null
    };
    let row = json!({
        "idle":idle,
        "agents":count, "shared":shared, "startup_ms":startup.as_millis(),
        "turn_wall_ms":elapsed.as_millis(), "turn_us":distribution(turns),
        "sqlite_wait_us":distribution(waits), "transaction_us":distribution(held),
        "writes_count_wait_us_transaction_us":by_operation,
    });
    hang_guard(try_join_all(agents.into_iter().map(Agent::stop))).await??;
    ensure!(
        server.prompts().await.len() == count * ROUNDS,
        "Unexpected model request count"
    );
    println!("{row}");
    Ok(())
}

fn distribution(mut values: Vec<u128>) -> Value {
    values.sort_unstable();
    let percentile = |p: usize| values[(values.len() * p).div_ceil(100) - 1];
    json!({"n":values.len(),"p50":percentile(50),"p95":percentile(95),"p99":percentile(99),"max":values.last()})
}

#[cfg(target_os = "linux")]
async fn idle(agents: &[Agent]) -> Result<Value> {
    let processes: Vec<_> = agents
        .iter()
        .map(|agent| {
            let pid = agent
                .child
                .id()
                .ok_or_eyre("ACP exited during measurement")?;
            color_eyre::eyre::Ok(std::path::PathBuf::from(format!("/proc/{pid}")))
        })
        .collect::<Result<_>>()?;
    let mut private_kib = 0_u64;
    let mut tasks = Vec::new();
    for process in processes {
        for line in fs::read_to_string(process.join("smaps_rollup"))?.lines() {
            if line.starts_with("Private_Clean:") || line.starts_with("Private_Dirty:") {
                private_kib += line
                    .split_whitespace()
                    .nth(1)
                    .ok_or_eyre("Missing private memory")?
                    .parse::<u64>()?;
            }
        }
        for entry in fs::read_dir(process.join("task"))? {
            tasks.push(entry?.path().join("schedstat"));
        }
    }
    let cpu = || -> Result<Vec<u64>> {
        tasks
            .iter()
            .map(|path| {
                let data = fs::read_to_string(path)?;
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
    Ok(
        json!({"wall_ms":started.elapsed().as_millis(),"cpu_us":cpu_ns / 1000,"private_kib":private_kib,"threads":tasks.len()}),
    )
}

#[cfg(not(target_os = "linux"))]
fn idle(_agents: &[Agent]) -> std::future::Ready<Result<Value>> {
    std::future::ready(Ok(Value::Null))
}

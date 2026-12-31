use std::time::Duration;

use super::*;
use allocator::Probe;
use memory::{Processes, pid};
use payload::{Case, Fixture};

mod allocator;
mod memory;
mod payload;

const LAYOUT: Layout = Layout::SocketClients;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "short memory diagnostic, not a timed workload"]
async fn shared_server() -> Result<()> {
    run(2, 1, 64 * 1024, Duration::from_millis(20)).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ten batches per workload, run alone with --release --ignored --nocapture"]
async fn sustained_shared_server() -> Result<()> {
    run(10, 8, 512 * 1024, Duration::from_secs(1)).await
}

async fn run(batches: usize, count: usize, bytes: usize, settle: Duration) -> Result<()> {
    let diagnostic = allocator::enabled()?;
    for case in [
        Case::LargeResponses,
        Case::Images,
        Case::ToolOutput,
        Case::Forks,
        Case::Reconnect,
    ] {
        let root = fixtures::directory()?;
        let fixture = Fixture::new(root.path(), case, batches * count, bytes)?;
        let socket = root.path().join("glibc.sock");
        let listener = diagnostic
            .then(|| tokio::net::UnixListener::bind(&socket))
            .transpose()?;
        let mut agent = hang_guard(fixture.start(diagnostic.then_some(&socket))).await??;
        let source = agent.session.clone();
        ensure!(
            hang_guard(agent.prompt(0)).await?? == fixture.seed
                && fixture.model.take_prompts().await.len() == 1,
            "Wrong initial reply"
        );
        let server_pid = || {
            LAYOUT
                .server_pid(root.path(), &[])?
                .ok_or_eyre("Missing shared server")
        };
        let mut processes = Processes {
            server: server_pid()?,
            survivor: pid(&agent)?,
            peers: Vec::new(),
        };
        let mut probe = match listener {
            Some(listener) => Some(hang_guard(Probe::accept(listener, &processes)).await??),
            None => None,
        };
        let mut settled = vec![allocator::sample(&processes, probe.as_mut(), false).await?];
        println!(
            "{}",
            json!({
                "case":case, "processes":processes, "initial":settled[0],
                "batches":batches, "per_batch":count, "settle_ms":settle.as_millis(),
                "payload_bytes":fixture.payload_bytes(),
            })
        );
        for batch in 1..=batches {
            let peers = if case == Case::Reconnect { count } else { 0 };
            let mut clients =
                hang_guard(try_join_all((0..peers).map(|_| fixture.start_peer()))).await??;
            processes.peers = clients.iter().map(pid).collect::<Result<_>>()?;
            let mut sessions = Vec::new();
            let load = async {
                if case == Case::Reconnect {
                    try_join_all(
                        clients
                            .iter_mut()
                            .map(|client| fixture.replay_source(client, &source)),
                    )
                    .await?;
                } else {
                    for number in (batch - 1) * count + 1..=batch * count {
                        fixture.turn(&mut agent, &source, number).await?;
                        sessions.push(agent.session.clone());
                    }
                }
                color_eyre::eyre::Ok(())
            };
            let active = hang_guard(processes.active(load)).await??;
            let peer_pids = std::mem::take(&mut processes.peers);
            hang_guard(try_join_all(clients.into_iter().map(Agent::stop))).await??;
            for session in sessions {
                agent.session = session;
                hang_guard(delete(&mut agent)).await??;
            }
            hang_guard(fixture.replay_source(&mut agent, &source)).await??;
            let (list, _) = hang_guard(agent.request(7, "session/list", json!({}))).await??;
            ensure!(
                list["sessions"]
                    .as_array()
                    .is_some_and(|all| all.len() == 1)
                    && list["sessions"][0]["sessionId"] == source,
                "Unexpected sessions after cleanup"
            );
            let released = processes.sample()?;
            tokio::time::sleep(settle).await;
            ensure!(
                server_pid()? == processes.server && pid(&agent)? == processes.survivor,
                "Shared server or surviving client changed"
            );
            settled.push(allocator::sample(&processes, probe.as_mut(), false).await?);
            println!(
                "{}",
                json!({
                    "case":case, "batch":batch, "peer_pids":peer_pids, "active":active,
                    "released":released, "settled":settled.last(),
                })
            );
        }
        ensure!(
            fixture.model.take_prompts().await.is_empty(),
            "Unexpected model requests"
        );
        println!(
            "{}",
            json!({"case":case, "settled_trends":memory::trends(&settled)?})
        );
        if diagnostic {
            let before = allocator::sample(&processes, probe.as_mut(), false).await?;
            let after = allocator::sample(&processes, probe.as_mut(), true).await?;
            println!(
                "{}",
                json!({"case":case, "before_malloc_trim":before, "after_malloc_trim":after})
            );
        }
        hang_guard(agent.stop()).await??;
        ensure!(
            !kraai_perf::storage(root.path())
                .join("shared-runtime/pid")
                .try_exists()?,
            "Server still running without clients"
        );
    }
    Ok(())
}

async fn delete(agent: &mut Agent) -> Result<()> {
    agent
        .request(5, "session/delete", json!({"sessionId":agent.session}))
        .await?;
    Ok(())
}

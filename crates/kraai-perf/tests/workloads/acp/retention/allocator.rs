use tokio::io::AsyncReadExt;
use tokio::net::UnixListener;

use super::*;

pub(super) struct Probe {
    server: UnixStream,
    survivor: UnixStream,
}

pub(super) fn enabled() -> Result<bool> {
    let enabled = std::env::var_os("KRAAI_PERF_GLIBC_PROBE").as_deref() == Some("1".as_ref());
    if enabled {
        ensure!(
            cfg!(all(target_os = "linux", target_env = "gnu")),
            "The allocator probe requires Linux with glibc"
        );
        println!(
            "{}",
            json!({
                "diagnostic":"glibc mallinfo2, malloc_trim(0) after the last settled batch",
                "limitations":[
                    "One extra thread and socket per measured process. No timing samples.",
                    "Arena in-use bytes include thread caches. Mapped bytes are separate.",
                    "Free bytes need not be resident. A trim cannot identify live objects or leaks."
                ],
            })
        );
    }
    Ok(enabled)
}

impl Probe {
    pub(super) async fn accept(listener: UnixListener, processes: &Processes) -> Result<Self> {
        let (survivor, _) = listener.accept().await?;
        let (server, _) = listener.accept().await?;
        ensure!(
            survivor.peer_cred()?.pid() == Some(processes.survivor.try_into()?)
                && server.peer_cred()?.pid() == Some(processes.server.try_into()?),
            "Wrong allocator probe processes"
        );
        Ok(Self { server, survivor })
    }
}

pub(super) async fn sample(
    processes: &Processes,
    probe: Option<&mut Probe>,
    trim: bool,
) -> Result<memory::Sample> {
    let Some(probe) = probe else {
        return processes.sample();
    };
    let server = hang_guard(read(&mut probe.server, trim)).await??;
    let survivor = hang_guard(read(&mut probe.survivor, trim)).await??;
    let mut sample = processes.sample()?;
    sample.server["glibc"] = server;
    sample.survivor["glibc"] = survivor;
    Ok(sample)
}

async fn read(stream: &mut UnixStream, trim: bool) -> Result<Value> {
    stream.write_u8(u8::from(trim)).await?;
    let released = stream.read_u8().await?;
    let allocated = stream.read_u64().await?;
    let free = stream.read_u64().await?;
    let mapped = stream.read_u64().await?;
    ensure!(released <= u8::from(trim), "Unexpected malloc_trim result");
    ensure!(allocated > 0, "No glibc arena allocations");
    Ok(json!({
        "arena_in_use_bytes":allocated, "arena_free_bytes":free, "mmapped_bytes":mapped,
        "trim_released":trim.then_some(released != 0),
    }))
}

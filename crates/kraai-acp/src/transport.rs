use std::io;
use std::ops::Deref;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use agent_client_protocol::{
    Client, ConnectTo, Lines, Role,
    v1::{ConnectionTo, schema as acp},
};
use futures::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, Stream, StreamExt, io::BufReader};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
mod unix;

const OUTPUT_BYTES: usize = 64 * 1024 * 1024;
const ENVELOPE_BYTES: usize = 128;
const CLOSED_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(crate) struct Budget {
    bytes: Arc<AtomicUsize>,
    released: Arc<Notify>,
    failed: CancellationToken,
    limit: usize,
}

impl Budget {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Arc::default(),
            released: Arc::default(),
            failed: CancellationToken::new(),
            limit,
        }
    }

    fn reserve(&self, bytes: usize) -> agent_client_protocol::Result<()> {
        if self.failed.is_cancelled() || !self.try_reserve(bytes) {
            self.failed.cancel();
            return Err(crate::error::internal("ACP output capacity exceeded"));
        }
        Ok(())
    }

    fn try_reserve(&self, bytes: usize) -> bool {
        self.bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current
                    .checked_add(bytes)
                    .filter(|total| *total <= self.limit)
            })
            .is_ok()
    }

    async fn reserve_wait(&self, bytes: usize) -> agent_client_protocol::Result<()> {
        if bytes > self.limit {
            return self.reserve(bytes);
        }
        loop {
            let released = self.released.notified();
            if self.failed.is_cancelled() {
                return Err(crate::error::internal("ACP output capacity exceeded"));
            }
            if self.try_reserve(bytes) {
                return Ok(());
            }
            tokio::select! {
                () = self.failed.cancelled() => {},
                () = released => {},
            }
        }
    }

    fn release(&self, bytes: usize) {
        self.bytes.fetch_sub(bytes, Ordering::AcqRel);
        self.released.notify_waiters();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClientFeatures {
    pub(crate) notices: bool,
    pub(crate) compaction: bool,
    pub(crate) boolean_options: bool,
}

#[derive(Clone)]
pub(crate) struct Connection {
    inner: ConnectionTo<Client>,
    budget: Budget,
    pub(crate) client: ClientFeatures,
}

impl Connection {
    pub(crate) fn new(inner: ConnectionTo<Client>, budget: Budget, client: ClientFeatures) -> Self {
        Self {
            inner,
            budget,
            client,
        }
    }

    pub(crate) fn send_notification(
        &self,
        notification: acp::SessionNotification,
    ) -> agent_client_protocol::Result<()> {
        let bytes = notification_size(&notification)?;
        self.budget.reserve(bytes)?;
        self.send_reserved(notification, bytes)
    }

    pub(crate) async fn send_notification_wait(
        &self,
        notification: acp::SessionNotification,
    ) -> agent_client_protocol::Result<()> {
        let bytes = notification_size(&notification)?;
        self.budget.reserve_wait(bytes).await?;
        self.send_reserved(notification, bytes)
    }

    fn send_reserved(
        &self,
        notification: acp::SessionNotification,
        bytes: usize,
    ) -> agent_client_protocol::Result<()> {
        if let Err(error) = self.inner.send_notification(notification) {
            self.budget.release(bytes);
            return Err(error);
        }
        Ok(())
    }
}

impl Deref for Connection {
    type Target = ConnectionTo<Client>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

pub struct Stdio {
    pub(crate) budget: Budget,
    pub(crate) client: Arc<OnceLock<ClientFeatures>>,
}

impl Stdio {
    #[must_use]
    pub fn new() -> Self {
        Self {
            budget: Budget::new(OUTPUT_BYTES),
            client: Arc::default(),
        }
    }
}

impl Default for Stdio {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Default)]
struct SerializedSize(usize);

impl io::Write for SerializedSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized_size(value: &impl serde::Serialize) -> serde_json::Result<usize> {
    let mut size = SerializedSize::default();
    serde_json::to_writer(&mut size, value)?;
    Ok(size.0)
}

fn notification_size(
    notification: &acp::SessionNotification,
) -> agent_client_protocol::Result<usize> {
    serialized_size(notification)
        .map(|bytes| bytes + ENVELOPE_BYTES)
        .map_err(|error| crate::error::internal(error.to_string()))
}

#[derive(serde::Deserialize)]
struct WireFrame<'a> {
    method: Option<&'a str>,
    #[serde(borrow)]
    params: Option<&'a serde_json::value::RawValue>,
}

// The protocol crate drops `clientCapabilities` from a request for a newer version, but a client
// that also speaks v1 lists its v1 capabilities there.
fn client_features(line: &str) -> Option<ClientFeatures> {
    let frame: WireFrame<'_> = serde_json::from_str(line).ok()?;
    if frame.method != Some("initialize") {
        return None;
    }
    let request = frame
        .params
        .and_then(|params| serde_json::from_str::<acp::InitializeRequest>(params.get()).ok());
    // T3 Code draws boolean options as switches but does not advertise them.
    let is_t3_code = request
        .as_ref()
        .and_then(|request| request.client_info.as_ref())
        .is_some_and(|client| client.name.starts_with("t3-code"));
    let session = request
        .and_then(|request| request.client_capabilities.session)
        .unwrap_or_default();
    Some(ClientFeatures {
        notices: session.notices.is_some(),
        compaction: session.compaction.is_some(),
        boolean_options: is_t3_code
            || session
                .config_options
                .is_some_and(|options| options.boolean.is_some()),
    })
}

async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin + Send),
    line: &str,
    budget: &Budget,
    closed: &CancellationToken,
    timeout: Duration,
) -> io::Result<()> {
    if line.len() > OUTPUT_BYTES {
        budget.failed.cancel();
        return Err(io::Error::other("ACP output frame exceeds capacity"));
    }
    let value: WireFrame<'_> = serde_json::from_str(line)?;
    let reservation = if value.method == Some("session/update") {
        value
            .params
            .ok_or_else(|| io::Error::other("ACP update omitted params"))?
            .get()
            .len()
            + ENVELOPE_BYTES
    } else {
        0
    };
    let write = async {
        writer.write_all(line.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await
    };
    let expired = async {
        closed.cancelled().await;
        tokio::time::sleep(timeout).await;
    };
    tokio::select! {
        result = write => result?,
        () = expired => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "ACP client closed its input and stopped reading output",
            ));
        }
    }
    budget.release(reservation);
    Ok(())
}

fn cancel_when_finished<T>(
    input: impl Stream<Item = T>,
    closed: CancellationToken,
) -> impl Stream<Item = T> {
    let guard = closed.drop_guard();
    input.chain(
        futures::stream::once(async move {
            drop(guard);
            None
        })
        .filter_map(std::future::ready),
    )
}

fn unblock<T>(stream: T) -> blocking::Unblock<T> {
    blocking::Unblock::with_capacity(64 * 1024, stream)
}

impl<R: Role> ConnectTo<R> for Stdio {
    async fn connect_to(
        self,
        agent: impl ConnectTo<R::Counterpart>,
    ) -> agent_client_protocol::Result<()> {
        let _closed = self.budget.failed.clone().drop_guard();
        #[cfg(unix)]
        let (stdin, _stdin_flags) =
            unix::input(io::stdin()).map_err(agent_client_protocol::Error::into_internal_error)?;
        #[cfg(unix)]
        let (stdout, _stdout_flags) = unix::output(io::stdout())
            .map_err(agent_client_protocol::Error::into_internal_error)?;
        #[cfg(not(unix))]
        let (stdin, stdout) = (unblock(io::stdin()), unblock(io::stdout()));
        let closed = CancellationToken::new();
        let sink = futures::sink::unfold(
            (stdout, self.budget.clone(), closed.clone()),
            async move |(mut writer, budget, closed), line: String| {
                write_frame(&mut writer, &line, &budget, &closed, CLOSED_WRITE_TIMEOUT).await?;
                Ok::<_, io::Error>((writer, budget, closed))
            },
        );
        let client = self.client.clone();
        let lines = BufReader::new(stdin).lines().inspect(move |line| {
            if client.get().is_none()
                && let Ok(line) = line
                && let Some(features) = client_features(line)
            {
                let _ = client.set(features);
            }
        });
        let input = cancel_when_finished(lines, closed);
        let protocol = ConnectTo::<R>::connect_to(Lines::new(sink, input), agent);
        tokio::select! {
            biased;
            () = self.budget.failed.cancelled() => Err(crate::error::internal("ACP output capacity exceeded")),
            result = protocol => result,
        }
    }
}

#[cfg(test)]
mod tests;

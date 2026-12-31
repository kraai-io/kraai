use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use kraai_runtime::{RuntimeClient, RuntimeHandle, RuntimeResult, RuntimeStartupState};
use tokio::sync::watch;

pub(crate) struct Runtimes {
    current: watch::Sender<RuntimeHandle>,
    shared: Option<(RuntimeClient, PathBuf)>,
    closed: AtomicBool,
}

impl From<RuntimeHandle> for Runtimes {
    fn from(runtime: RuntimeHandle) -> Self {
        Self {
            current: watch::channel(runtime).0,
            shared: None,
            closed: AtomicBool::new(false),
        }
    }
}

impl Runtimes {
    pub(crate) fn shared(client: RuntimeClient, program: PathBuf) -> Self {
        let runtime = client
            .clone()
            .connect_shared_on(&tokio::runtime::Handle::current(), program.clone());
        Self {
            shared: Some((client, program)),
            ..runtime.into()
        }
    }

    pub(crate) fn current(&self) -> RuntimeHandle {
        self.current.borrow().clone()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<RuntimeHandle> {
        self.current.subscribe()
    }

    pub(crate) fn acquire(&self) -> watch::Receiver<RuntimeHandle> {
        if let Some((client, program)) = &self.shared {
            self.current.send_if_modified(|runtime| {
                if self.closed.load(Ordering::Acquire)
                    || !matches!(runtime.startup_status(), RuntimeStartupState::Failed(_))
                {
                    return false;
                }
                *runtime = client
                    .clone()
                    .connect_shared_on(&tokio::runtime::Handle::current(), program.clone());
                true
            });
        }
        self.subscribe()
    }

    pub(crate) async fn shutdown(&self) -> RuntimeResult<()> {
        self.closed.store(true, Ordering::Release);
        self.current().shutdown().await
    }
}

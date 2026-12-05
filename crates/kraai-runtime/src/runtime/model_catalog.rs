use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::core::RuntimeCore;
use crate::Event;
use crate::handle::RuntimeEventSender;

impl RuntimeCore {
    pub(crate) fn spawn_model_catalog_forwarder(&self) -> JoinHandle<()> {
        tokio::spawn(forward_model_catalog_updates(
            self.agent_manager
                .cloned_provider_manager()
                .subscribe_model_catalog(),
            self.event_tx.clone(),
        ))
    }
}

async fn forward_model_catalog_updates(
    mut updates: watch::Receiver<u64>,
    events: RuntimeEventSender,
) {
    while updates.changed().await.is_ok() {
        events.send(Event::ModelsUpdated);
    }
}

#[cfg(test)]
mod tests;

use std::time::Duration;

use rmcp::service::RunningService;
use rmcp::{Peer, RoleClient};

use super::Handler;

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

// `Peer`'s channel type names a semaphore permit it never holds, so without this trait object
// `clippy::significant_drop_tightening` fires on every binding that can reach a `Server`.
#[async_trait::async_trait]
pub(super) trait Connection: Send {
    fn peer(&self) -> &Peer<RoleClient>;
    fn cancel(&self);
    async fn close(&mut self);
}

#[async_trait::async_trait]
impl Connection for RunningService<RoleClient, Handler> {
    fn peer(&self) -> &Peer<RoleClient> {
        self.peer()
    }

    fn cancel(&self) {
        self.cancellation_token().cancel();
    }

    async fn close(&mut self) {
        let _ = self.close_with_timeout(SHUTDOWN_TIMEOUT).await;
    }
}

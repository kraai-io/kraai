use std::collections::BTreeMap;
use std::sync::Arc;

use kraai_types::SessionId;

use super::RuntimeHandle;

impl RuntimeHandle {
    pub(crate) fn set_client_environment(
        &self,
        session_id: &SessionId,
        environment: Option<Arc<BTreeMap<String, String>>>,
    ) {
        self.event_tx.release_control(session_id, 0);
        self.event_tx
            .authorize(session_id, 0, true, environment)
            .unwrap();
    }
}

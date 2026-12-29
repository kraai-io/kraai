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
        self.event_tx
            .install_test_environment(session_id, environment);
    }
}

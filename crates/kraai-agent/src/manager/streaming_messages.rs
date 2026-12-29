use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct StreamingMessages {
    by_id: BTreeMap<MessageId, StdMutex<StreamingMessageState>>,
    by_session: BTreeMap<SessionId, BTreeSet<MessageId>>,
}

impl StreamingMessages {
    pub(super) fn insert(&mut self, state: StreamingMessageState) {
        let id = state.message.id.clone();
        self.remove(&id);
        self.by_session
            .entry(state.session_id.clone())
            .or_default()
            .insert(id.clone());
        self.by_id.insert(id, StdMutex::new(state));
    }

    pub(super) fn remove(&mut self, id: &MessageId) -> Option<StreamingMessageState> {
        let state = self
            .by_id
            .remove(id)?
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(ids) = self.by_session.get_mut(&state.session_id) {
            ids.remove(id);
            if ids.is_empty() {
                self.by_session.remove(&state.session_id);
            }
        }
        Some(state)
    }

    pub(super) fn discard(&mut self, session_id: &SessionId) {
        if let Some(ids) = self.by_session.remove(session_id) {
            for id in ids {
                self.by_id.remove(&id);
            }
        }
    }

    pub(super) fn contains_session(&self, session_id: &SessionId) -> bool {
        self.by_session.contains_key(session_id)
    }

    pub(super) fn sessions(&self) -> impl Iterator<Item = &SessionId> {
        self.by_session.keys()
    }

    pub(super) fn ids(&self, session_id: &SessionId) -> impl Iterator<Item = &MessageId> {
        self.by_session.get(session_id).into_iter().flatten()
    }

    pub(super) fn lock(&self, id: &MessageId) -> Option<MutexGuard<'_, StreamingMessageState>> {
        self.by_id.get(id).map(lock)
    }

    pub(super) fn iter_mut(
        &mut self,
    ) -> impl Iterator<Item = (&MessageId, &mut StreamingMessageState)> {
        self.by_id
            .iter_mut()
            .map(|(id, state)| (id, state.get_mut().unwrap_or_else(PoisonError::into_inner)))
    }
}

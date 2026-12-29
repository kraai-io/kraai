use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use kraai_types::SessionId;

#[derive(Default)]
pub(super) struct BySession<T>(Mutex<Registry<T>>);

#[derive(Default)]
struct Registry<T> {
    entries: HashMap<SessionId, Weak<T>>,
    until_cleanup: usize,
}

impl<T: Default> BySession<T> {
    pub(super) fn get(&self, id: &SessionId) -> Option<Arc<T>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .get(id)
            .and_then(Weak::upgrade)
    }

    pub(super) fn get_or_create(&self, id: &SessionId) -> Arc<T> {
        let mut registry = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(value) = registry.entries.get(id).and_then(Weak::upgrade) {
            return value;
        }
        if registry.until_cleanup == 0 {
            registry
                .entries
                .retain(|_, entry| entry.strong_count() != 0);
            registry.until_cleanup = registry.entries.len().max(64);
        }
        registry.until_cleanup -= 1;
        let value = Arc::new(T::default());
        registry.entries.insert(id.clone(), Arc::downgrade(&value));
        drop(registry);
        value
    }
}

#[cfg(test)]
mod tests;

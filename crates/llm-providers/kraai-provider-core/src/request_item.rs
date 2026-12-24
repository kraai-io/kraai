use std::borrow::Borrow;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use kraai_types::{ConversationItem, Message};

#[derive(Clone)]
pub struct RequestItem(Arc<Shared>);

struct Shared {
    source: Source,
    hash: OnceLock<u64>,
    estimated_tokens: OnceLock<usize>,
}

enum Source {
    Item(ConversationItem),
    Message(Arc<Message>),
}

impl RequestItem {
    fn new(source: Source) -> Self {
        Self(Arc::new(Shared {
            source,
            hash: OnceLock::new(),
            estimated_tokens: OnceLock::new(),
        }))
    }

    /// Clones share the first result, so every caller must pass the same function.
    pub fn hash_once(&self, hash: impl FnOnce(&ConversationItem) -> u64) -> u64 {
        *self.0.hash.get_or_init(|| hash(self))
    }

    pub fn estimated_tokens(&self) -> usize {
        *self
            .0
            .estimated_tokens
            .get_or_init(|| self.deref().estimated_tokens())
    }

    pub fn shares_item_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl From<ConversationItem> for RequestItem {
    fn from(item: ConversationItem) -> Self {
        Self::new(Source::Item(item))
    }
}

impl From<Arc<Message>> for RequestItem {
    fn from(message: Arc<Message>) -> Self {
        Self::new(Source::Message(message))
    }
}

impl Deref for RequestItem {
    type Target = ConversationItem;

    fn deref(&self) -> &ConversationItem {
        match &self.0.source {
            Source::Item(item) => item,
            Source::Message(message) => &message.content,
        }
    }
}

impl Borrow<ConversationItem> for RequestItem {
    fn borrow(&self) -> &ConversationItem {
        self
    }
}

impl std::fmt::Debug for RequestItem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.deref().fmt(formatter)
    }
}

impl serde::Serialize for RequestItem {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.deref().serialize(serializer)
    }
}

impl PartialEq for RequestItem {
    fn eq(&self, other: &Self) -> bool {
        self.shares_item_with(other) || **self == **other
    }
}

impl PartialEq<ConversationItem> for RequestItem {
    fn eq(&self, other: &ConversationItem) -> bool {
        **self == *other
    }
}

#[cfg(test)]
mod tests;

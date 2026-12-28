use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use color_eyre::eyre::{Report, Result, eyre};
use kraai_types::{Message, MessageId};
use rusqlite::Connection;

use crate::MessageStore;
use crate::outline::{MessageOutline, read_outline};
use crate::stream_deltas::{StreamCache, read_message};

pub(crate) fn missing_history_message(id: &MessageId) -> Report {
    eyre!("Message {id} disappeared while reading session history")
}

pub(crate) fn history_cycle(id: &MessageId) -> Report {
    eyre!("Corrupt message parent graph: cycle repeats message {id}")
}

pub(crate) struct HistoryChain<'a> {
    connection: &'a Connection,
    streams: Option<&'a StreamCache>,
    next: Option<MessageId>,
    visited: HashSet<MessageId>,
}

impl<'a> HistoryChain<'a> {
    pub(crate) fn new(connection: &'a Connection, from: Option<MessageId>) -> Self {
        Self {
            connection,
            streams: None,
            next: from,
            visited: HashSet::new(),
        }
    }

    pub(crate) fn with_streams(mut self, streams: &'a StreamCache) -> Self {
        self.streams = Some(streams);
        self
    }

    pub(crate) fn messages(&mut self, limit: usize) -> Result<Vec<Message>> {
        let mut messages = Vec::new();
        while messages.len() < limit
            && let Some(message) = self.advance(read_message, |message| &message.parent_id)?
        {
            messages.push(message);
        }
        Ok(messages)
    }

    pub(crate) fn next_id(&self) -> Option<&MessageId> {
        self.next.as_ref()
    }

    pub(crate) fn skip(&mut self, count: usize) -> Result<()> {
        for _ in 0..count {
            if self
                .advance(read_outline, |outline| &outline.parent_id)?
                .is_none()
            {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn outlines_before(
        &mut self,
        end: Option<&MessageId>,
    ) -> Result<Vec<MessageOutline>> {
        let mut outlines = Vec::new();
        while (end.is_none() || self.next_id() != end)
            && let Some(outline) = self.advance(read_outline, |outline| &outline.parent_id)?
        {
            outlines.push(outline);
        }
        Ok(outlines)
    }

    fn advance<T>(
        &mut self,
        read: impl FnOnce(&Connection, &str, Option<&StreamCache>) -> Result<Option<T>>,
        parent: impl FnOnce(&T) -> &Option<MessageId>,
    ) -> Result<Option<T>> {
        let Some(id) = self.next.take() else {
            return Ok(None);
        };
        if !self.visited.insert(id.clone()) {
            return Err(history_cycle(&id));
        }
        let message = read(self.connection, id.as_str(), self.streams)?
            .ok_or_else(|| missing_history_message(&id))?;
        self.next.clone_from(parent(&message));
        Ok(Some(message))
    }
}

/// Pages double in size, so callers that stop early read little and full walks take a
/// logarithmic number of store round trips.
pub struct HistoryCursor<'a> {
    store: &'a dyn MessageStore,
    overlay: Option<&'a HashMap<MessageId, Arc<Message>>>,
    next: Option<MessageId>,
    visited: HashSet<MessageId>,
    page_size: usize,
}

impl<'a> HistoryCursor<'a> {
    pub fn new(store: &'a dyn MessageStore, from: Option<MessageId>) -> Self {
        Self {
            store,
            overlay: None,
            next: from,
            visited: HashSet::new(),
            page_size: 1,
        }
    }

    pub fn with_overlay(mut self, overlay: &'a HashMap<MessageId, Arc<Message>>) -> Self {
        self.overlay = Some(overlay);
        self
    }

    pub fn next_id(&self) -> Option<&MessageId> {
        self.next.as_ref()
    }

    pub fn pass<'m>(&mut self, messages: impl IntoIterator<Item = &'m Message>) -> Result<()> {
        let mut last = None;
        for message in messages {
            if !self.visited.insert(message.id.clone()) {
                return Err(history_cycle(&message.id));
            }
            last = Some(message);
        }
        if let Some(last) = last {
            self.next.clone_from(&last.parent_id);
        }
        Ok(())
    }

    pub async fn next_page(&mut self) -> Result<Option<Vec<Message>>> {
        let Some(mut cursor) = self.next.take() else {
            return Ok(None);
        };
        let overlay = self.overlay;
        let mut page = Vec::new();
        while let Some(message) = overlay.and_then(|overlay| overlay.get(&cursor)) {
            self.push(&mut page, cursor, message.as_ref().clone())?;
            match message.parent_id.clone() {
                Some(parent) if page.len() < self.page_size => cursor = parent,
                _ => return Ok(Some(self.finish_page(page))),
            }
        }
        let mut requested = Some(cursor.clone());
        for message in self
            .store
            .read_history(&cursor, self.page_size - page.len())
            .await?
        {
            let id = requested
                .take()
                .ok_or_else(|| eyre!("History page continued past the root"))?;
            requested = message.parent_id.clone();
            let message = overlay
                .and_then(|overlay| overlay.get(&id))
                .map(|message| message.as_ref().clone())
                .unwrap_or(message);
            self.push(&mut page, id, message)?;
        }
        Ok(Some(self.finish_page(page)))
    }

    pub async fn read_page(mut self, limit: usize) -> Result<(Vec<Message>, Option<MessageId>)> {
        self.page_size = limit.max(1);
        let page = self.next_page().await?.unwrap_or_default();
        Ok((page, self.next))
    }

    pub async fn read_to_root(mut self) -> Result<Vec<Message>> {
        self.page_size = usize::MAX;
        let mut history = Vec::new();
        while let Some(page) = self.next_page().await? {
            history.extend(page);
        }
        Ok(history)
    }

    fn push(&mut self, page: &mut Vec<Message>, id: MessageId, message: Message) -> Result<()> {
        if !self.visited.insert(id.clone()) {
            return Err(history_cycle(&id));
        }
        page.push(message);
        Ok(())
    }

    fn finish_page(&mut self, page: Vec<Message>) -> Vec<Message> {
        self.next = page.last().and_then(|message| message.parent_id.clone());
        self.page_size = self.page_size.saturating_mul(2);
        page
    }
}

pub fn history_by_id(history: Vec<Message>) -> BTreeMap<MessageId, Message> {
    let mut indexed = BTreeMap::new();
    for message in history {
        indexed.entry(message.id.clone()).or_insert(message);
    }
    indexed
}

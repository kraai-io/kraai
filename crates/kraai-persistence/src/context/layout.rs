use color_eyre::eyre::Result;
use kraai_types::{MessageId, ModelId, ProviderId, SessionId};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::database::{read_record, write_record};

use super::ContextStateDocument;

/// Item hashes of a request built for `latest`, the message the reply follows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestLayout {
    pub latest: MessageId,
    pub items: Vec<u64>,
    pub estimated_tokens: usize,
    #[serde(default)]
    pub observed: bool,
    /// The document generation the layout was saved with. The store sets it.
    #[serde(default)]
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLayout {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub layout: RequestLayout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLayouts {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    #[serde(default)]
    pub submitted: Option<RequestLayout>,
    #[serde(default)]
    pub pending: Option<RequestLayout>,
}

/// What reported usage showed about prompt caching for one provider and model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheObservation {
    #[serde(default)]
    pub writes: bool,
    #[serde(default)]
    pub tokens_permille: Option<u32>,
}

/// Request layouts of one session, kept apart from its entries so recording a request as sent
/// does not rewrite every snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionLayouts(pub Vec<ModelLayouts>);

const LAYOUTS: &str = "context_layouts";

pub(super) fn read_layouts(connection: &Connection, session: &SessionId) -> Result<SessionLayouts> {
    Ok(read_record(connection, LAYOUTS, session.as_str())?.unwrap_or_default())
}

pub(super) fn write_layouts(
    connection: &Connection,
    session: &SessionId,
    layouts: &SessionLayouts,
) -> Result<()> {
    write_record(
        connection,
        LAYOUTS,
        session.as_str(),
        Some(session),
        layouts,
    )
}

pub(super) fn observation_id(provider_id: &ProviderId, model_id: &ModelId) -> Result<String> {
    Ok(serde_json::to_string(&(provider_id, model_id))?)
}

impl ContextStateDocument {
    pub fn layouts(&self, provider_id: &ProviderId, model_id: &ModelId) -> Option<&ModelLayouts> {
        self.layouts
            .0
            .iter()
            .find(|layouts| &layouts.provider_id == provider_id && &layouts.model_id == model_id)
    }
}

impl SessionLayouts {
    pub(super) fn for_model(
        &mut self,
        provider_id: &ProviderId,
        model_id: &ModelId,
    ) -> &mut ModelLayouts {
        let found = self.0.iter().position(|layouts| {
            &layouts.provider_id == provider_id && &layouts.model_id == model_id
        });
        let index = found.unwrap_or_else(|| {
            self.0.push(ModelLayouts {
                provider_id: provider_id.clone(),
                model_id: model_id.clone(),
                submitted: None,
                pending: None,
            });
            self.0.len().saturating_sub(1)
        });
        let layouts = self.0.get_mut(index);
        layouts.unwrap_or_else(|| unreachable!("layouts were just found or added"))
    }

    pub(super) fn submit(
        &mut self,
        provider_id: &ProviderId,
        model_id: &ModelId,
        generation: u64,
    ) -> bool {
        let layouts = self.for_model(provider_id, model_id);
        if layouts
            .pending
            .as_ref()
            .is_none_or(|pending| pending.generation != generation)
        {
            return false;
        }
        layouts.submitted = layouts.pending.take();
        true
    }

    pub(super) fn mark_observed(&mut self, observed: &ModelLayout) {
        if let Some(submitted) = self
            .for_model(&observed.provider_id, &observed.model_id)
            .submitted
            .as_mut()
            .filter(|submitted| submitted.latest == observed.layout.latest)
        {
            submitted.observed = true;
        }
    }
}

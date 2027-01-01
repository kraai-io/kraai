use color_eyre::eyre::Result;
use kraai_types::{MessageId, ModelId, ProviderId, SessionId, TokenUsage};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::database::{read_record, write_record};

use super::ContextStateDocument;

const PERMILLE: u64 = 1000;

/// Item hashes of a request sent for `latest`, the message the reply follows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestLayout {
    pub latest: MessageId,
    pub items: Vec<u64>,
    pub estimated_tokens: usize,
    #[serde(default)]
    pub observed: bool,
    /// Unix time in seconds.
    #[serde(default)]
    pub sent_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLayout {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    pub layout: RequestLayout,
}

/// The latest reply whose reported usage was recorded, with the estimated size of the request
/// it answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredReply {
    pub reply: MessageId,
    pub estimated_tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLayouts {
    pub provider_id: ProviderId,
    pub model_id: ModelId,
    /// The last request the provider accepted.
    #[serde(default)]
    pub submitted: Option<RequestLayout>,
    #[serde(default)]
    pub measured: Option<MeasuredReply>,
}

/// What reported usage showed about prompt caching for one provider and model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheObservation {
    #[serde(default)]
    pub writes: bool,
    #[serde(default)]
    pub tokens_permille: Option<u32>,
    #[serde(default)]
    pub lifetime_secs: Option<u32>,
}

impl CacheObservation {
    /// Learns from the usage reported for the request `layout` describes. A miss never unlearns
    /// cache writes: it can follow an expired or evicted entry.
    pub fn record(&mut self, layout: &RequestLayout, usage: &TokenUsage) {
        let prompt = usage
            .input_tokens
            .saturating_add(usage.cache_read_tokens)
            .saturating_add(usage.cache_write_tokens);
        if layout.estimated_tokens > 0 && prompt > 0 {
            let measured = ratio(prompt, layout.estimated_tokens);
            self.tokens_permille = Some(match self.tokens_permille {
                Some(previous) => previous / 2 + measured / 2 + (previous % 2 + measured % 2) / 2,
                None => measured,
            });
        }
        self.writes |= usage.cache_write_tokens > 0;
        self.lifetime_secs = usage.cache_lifetime_secs.or(self.lifetime_secs);
    }

    /// Whether the provider has dropped what the request `layout` describes left in its cache.
    /// Never true when the provider does not report how long it keeps entries.
    pub fn expired(&self, layout: &RequestLayout, now: u64) -> bool {
        self.lifetime_secs
            .zip(layout.sent_at)
            .is_some_and(|(lifetime, sent_at)| now.saturating_sub(sent_at) > u64::from(lifetime))
    }
}

fn ratio(numerator: usize, denominator: usize) -> u32 {
    let value =
        (numerator as u128).saturating_mul(u128::from(PERMILLE)) / (denominator as u128).max(1);
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The usage a reply reported for the request `layout` describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyUsage {
    pub layout: ModelLayout,
    pub reply: MessageId,
    pub usage: TokenUsage,
}

/// Request layouts of one session, kept apart from its entries so recording a request as sent
/// does not rewrite every snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionLayouts(pub Vec<ModelLayouts>);

pub(super) const LAYOUTS: &str = "context_layouts";
const OBSERVATIONS: &str = "cache_observation";

pub(super) fn read_layouts(connection: &Connection, session: &SessionId) -> Result<SessionLayouts> {
    Ok(read_record(connection, LAYOUTS, session.as_str())?.unwrap_or_default())
}

pub(super) fn prepare_layouts<'a>(
    connection: &Connection,
    session: &'a SessionId,
) -> impl FnOnce(&Connection) -> Result<Option<SessionLayouts>> + use<'a> {
    super::prepare_record(connection, LAYOUTS, session, |json| {
        serde_json::from_str(json)
    })
}

pub(super) fn record_sent(
    connection: &Connection,
    session: &SessionId,
    layout: ModelLayout,
    mut layouts: SessionLayouts,
) -> Result<()> {
    let model = layouts.for_model(&layout.provider_id, &layout.model_id);
    model.submitted = Some(RequestLayout {
        observed: false,
        ..layout.layout
    });
    write_layouts(connection, session, &layouts)
}

fn write_layouts(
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

pub(super) fn read_observation(
    connection: &Connection,
    provider_id: &ProviderId,
    model_id: &ModelId,
) -> Result<Option<CacheObservation>> {
    read_record(
        connection,
        OBSERVATIONS,
        &observation_id(provider_id, model_id)?,
    )
}

/// Marks the sent request `reply` answered as observed and merges what its usage showed into
/// the latest stored observation, both or neither. Returns the stored observation.
pub(super) fn record_reply(
    connection: &Connection,
    session: &SessionId,
    reply: &ReplyUsage,
    read_layouts: impl FnOnce(&Connection) -> Result<Option<SessionLayouts>>,
) -> Result<Option<CacheObservation>> {
    let ModelLayout {
        provider_id,
        model_id,
        layout,
    } = &reply.layout;
    let id = observation_id(provider_id, model_id)?;
    let stored = read_record(connection, OBSERVATIONS, &id)?;
    let mut layouts = read_layouts(connection)?.unwrap_or_default();
    let model = layouts.for_model(provider_id, model_id);
    let Some(submitted) = model
        .submitted
        .as_mut()
        .filter(|submitted| !submitted.observed && *submitted == layout)
    else {
        return Ok(stored);
    };
    submitted.observed = true;
    model.measured = Some(MeasuredReply {
        reply: reply.reply.clone(),
        estimated_tokens: layout.estimated_tokens,
    });
    let mut observation = stored.unwrap_or_default();
    observation.record(layout, &reply.usage);
    write_record(connection, OBSERVATIONS, &id, None, &observation)?;
    write_layouts(connection, session, &layouts)?;
    Ok(Some(observation))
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
                measured: None,
            });
            self.0.len().saturating_sub(1)
        });
        let layouts = self.0.get_mut(index);
        layouts.unwrap_or_else(|| unreachable!("layouts were just found or added"))
    }
}

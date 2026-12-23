use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use kraai_types::{AssistantItem, ConversationItem, Message, MessageId, MessageStatus, ScriptCall};

use crate::app::executions;
use crate::app::state::AppState;
use crate::app::types::OptimisticMessage;
use crate::components::{ChatHistory, RenderedLines, StreamedText};

use super::ChatLayout;
use super::scroll::AnchoredSection;

pub(super) struct Section {
    pub(super) id: MessageId,
    pub(super) source: SectionSource,
}

pub(super) enum SectionSource {
    Message,
    Optimistic(usize),
    Script(Option<ScriptSource>),
    Group(Vec<MessageId>),
}

#[derive(Clone)]
pub(super) struct ScriptSource {
    message: MessageId,
    item: usize,
}

impl Section {
    fn is_group(&self) -> bool {
        matches!(self.source, SectionSource::Group(_))
    }
}

impl ChatLayout<'_> {
    pub(super) fn rebuild_sections(&mut self) {
        let chat = &self.state.chat;
        let chain = build_tip_chain(&chat.history, chat.tip_id.as_deref());
        let completed = completed_calls(&chain);
        let sources = if chat.scripts_expanded {
            script_sources(&chain, &completed)
        } else {
            HashMap::new()
        };

        let anchored_message = self.cache.anchored_message();
        let mut anchored = AnchoredSection::Missing;
        let mut sections: Vec<Section> = Vec::new();
        let mut grouping = false;
        for message in chain {
            let is_anchored = anchored_message == Some(&message.id);
            if !is_visible(message, &completed) {
                grouping &= matches!(message.content, ConversationItem::Assistant { .. });
                if is_anchored {
                    anchored = AnchoredSection::HiddenBefore(sections.len());
                }
                continue;
            }
            let source = match &message.content {
                ConversationItem::ScriptResult { call_id, .. } if chat.scripts_expanded => {
                    SectionSource::Script(sources.get(call_id.as_str()).cloned())
                }
                ConversationItem::ScriptResult { .. } => {
                    if grouping
                        && let Some(Section {
                            source: SectionSource::Group(messages),
                            ..
                        }) = sections.last_mut()
                    {
                        messages.push(message.id.clone());
                        if is_anchored {
                            anchored = AnchoredSection::Shown(sections.len() - 1);
                        }
                        continue;
                    }
                    SectionSource::Group(vec![message.id.clone()])
                }
                ConversationItem::Assistant { .. }
                | ConversationItem::User { .. }
                | ConversationItem::FileContext { .. }
                | ConversationItem::Compaction { .. }
                | ConversationItem::System { .. } => SectionSource::Message,
            };
            grouping = matches!(source, SectionSource::Group(_));
            if is_anchored {
                anchored = AnchoredSection::Shown(sections.len());
            }
            sections.push(Section {
                id: message.id.clone(),
                source,
            });
        }
        for (index, optimistic) in chat.optimistic_messages.iter().enumerate() {
            let id = MessageId::new(optimistic.local_id.clone());
            if anchored_message == Some(&id) {
                anchored = AnchoredSection::Shown(sections.len());
            }
            sections.push(Section {
                id,
                source: SectionSource::Optimistic(index),
            });
        }
        self.replace_sections(sections, completed, anchored);
    }

    fn replace_sections(
        &mut self,
        sections: Vec<Section>,
        completed: HashSet<String>,
        anchored: AnchoredSection,
    ) {
        let cache = &mut *self.cache;
        let before = std::mem::replace(&mut cache.sections, sections);
        let mut laid_out: HashMap<_, _> = std::mem::take(&mut cache.laid_out)
            .into_iter()
            .filter_map(|(index, laid_out)| Some((&before.get(index)?.id, laid_out)))
            .collect();
        for (index, section) in cache.sections.iter().enumerate().rev() {
            if laid_out.is_empty() {
                break;
            }
            if let Some(laid_out) = laid_out.remove(&section.id)
                && self.state.section_fingerprint(section, &completed) == laid_out.fingerprint
            {
                cache.laid_out.insert(index, laid_out);
            }
        }
        let regrouped = if let AnchoredSection::Shown(section) = anchored {
            let was_group = cache
                .anchored_section()
                .and_then(|section| before.get(section))
                .is_some_and(Section::is_group);
            was_group != cache.sections.get(section).is_some_and(Section::is_group)
        } else {
            false
        };
        cache.move_anchor(anchored, regrouped);
        cache.completed = completed;
        cache.streamed.clear();
        cache.epoch = Some(self.state.chat.epoch);
        cache.cards_epoch = self.state.chat.cards_epoch;
    }
}

impl AppState {
    pub(super) fn section_lines(
        &self,
        section: &Section,
        completed: &HashSet<String>,
        width: u16,
        streams: &mut HashMap<MessageId, Vec<StreamedText>>,
    ) -> RenderedLines {
        let history = &self.chat.history;
        match &section.source {
            SectionSource::Message => history
                .get(&section.id)
                .map(|message| self.message_lines(message, completed, width, streams))
                .unwrap_or_default(),
            SectionSource::Optimistic(index) => self
                .chat
                .optimistic_messages
                .get(*index)
                .map(|optimistic| {
                    self.message_lines(&optimistic_message(optimistic), completed, width, streams)
                })
                .unwrap_or_default(),
            SectionSource::Script(source) => {
                let Some(ConversationItem::ScriptResult {
                    outcome, output, ..
                }) = history.get(&section.id).map(|message| &message.content)
                else {
                    return RenderedLines::default();
                };
                let images = output.image_labels().collect::<Vec<_>>().join("\n");
                ChatHistory::build_script_lines(
                    &executions::script_view(
                        *outcome,
                        &output.text_only(),
                        &images,
                        source
                            .as_ref()
                            .and_then(|source| self.script_source(source)),
                    ),
                    width,
                )
                .into()
            }
            SectionSource::Group(messages) => {
                let results = messages.iter().filter_map(|id| {
                    if let ConversationItem::ScriptResult {
                        outcome, output, ..
                    } = &history.get(id)?.content
                    {
                        Some((*outcome, output.text_only()))
                    } else {
                        None
                    }
                });
                ChatHistory::build_script_group_lines(&executions::group_summary(results), width)
                    .into()
            }
        }
    }

    fn message_lines(
        &self,
        message: &Message,
        completed: &HashSet<String>,
        width: u16,
        streams: &mut HashMap<MessageId, Vec<StreamedText>>,
    ) -> RenderedLines {
        let writing = matches!(message.status, MessageStatus::Streaming { .. });
        let card = |call_id: &str| self.script_card(call_id, writing);
        let streamed = if writing {
            Some(streams.entry(message.id.clone()).or_default())
        } else {
            streams.get_mut(&message.id)
        };
        ChatHistory::build_message_lines(
            &without_completed_calls(message, completed),
            width,
            &card,
            streamed,
        )
    }

    pub(super) fn script_source(&self, source: &ScriptSource) -> Option<&str> {
        let ConversationItem::Assistant { items } =
            &self.chat.history.get(&source.message)?.content
        else {
            return None;
        };
        if let AssistantItem::ScriptCall(call) = items.get(source.item)? {
            Some(call.input.as_str())
        } else {
            None
        }
    }

    pub(super) fn has_pending_calls(&self, section: &Section, completed: &HashSet<String>) -> bool {
        matches!(section.source, SectionSource::Message)
            && self.chat.history.get(&section.id).is_some_and(|message| {
                matches!(&message.content, ConversationItem::Assistant { items }
                    if items.iter().any(|item| matches!(item, AssistantItem::ScriptCall(_))
                        && !is_completed_call(item, completed)))
            })
    }
}

fn optimistic_message(optimistic: &OptimisticMessage) -> Message {
    let content = if optimistic.is_queued {
        format!("{} [queued]", optimistic.content)
    } else {
        optimistic.content.clone()
    };
    Message {
        id: MessageId::new(optimistic.local_id.clone()),
        parent_id: None,
        content: ConversationItem::User {
            content: content.into(),
        },
        status: MessageStatus::Complete,
        agent_profile_id: None,
        generation: None,
    }
}

fn completed_calls(chain: &[&Message]) -> HashSet<String> {
    chain
        .iter()
        .filter_map(|message| {
            if let ConversationItem::ScriptResult { call_id, .. } = &message.content {
                Some(call_id.as_str().to_owned())
            } else {
                None
            }
        })
        .collect()
}

fn script_sources<'a>(
    chain: &[&'a Message],
    completed: &HashSet<String>,
) -> HashMap<&'a str, ScriptSource> {
    let mut sources = HashMap::new();
    for message in chain {
        let ConversationItem::Assistant { items } = &message.content else {
            continue;
        };
        for (item, content) in items.iter().enumerate() {
            if let AssistantItem::ScriptCall(ScriptCall { call_id, .. }) = content
                && completed.contains(call_id.as_str())
            {
                sources.insert(
                    call_id.as_str(),
                    ScriptSource {
                        message: message.id.clone(),
                        item,
                    },
                );
            }
        }
    }
    sources
}

pub(super) fn is_completed_call(item: &AssistantItem, completed: &HashSet<String>) -> bool {
    matches!(item, AssistantItem::ScriptCall(ScriptCall { call_id, .. })
        if completed.contains(call_id.as_str()))
}

pub(super) fn is_visible(message: &Message, completed: &HashSet<String>) -> bool {
    match &message.content {
        ConversationItem::Assistant { items } => items.iter().any(|item| match item {
            AssistantItem::Text { text, .. } => !text.trim().is_empty(),
            AssistantItem::ScriptCall(_) => !is_completed_call(item, completed),
            AssistantItem::Reasoning { .. } => false,
        }),
        ConversationItem::System { .. } | ConversationItem::Compaction { .. } => false,
        ConversationItem::User { .. }
        | ConversationItem::FileContext { .. }
        | ConversationItem::ScriptResult { .. } => true,
    }
}

pub(super) fn without_completed_calls<'a>(
    message: &'a Message,
    completed: &HashSet<String>,
) -> Cow<'a, Message> {
    let ConversationItem::Assistant { items } = &message.content else {
        return Cow::Borrowed(message);
    };
    if !items.iter().any(|item| is_completed_call(item, completed)) {
        return Cow::Borrowed(message);
    }
    Cow::Owned(Message {
        id: message.id.clone(),
        parent_id: message.parent_id.clone(),
        content: ConversationItem::Assistant {
            items: items
                .iter()
                .filter(|item| !is_completed_call(item, completed))
                .cloned()
                .collect(),
        },
        status: message.status.clone(),
        agent_profile_id: message.agent_profile_id.clone(),
        generation: message.generation.clone(),
    })
}

pub(in crate::app) fn build_tip_chain<'a>(
    history: &'a BTreeMap<MessageId, Message>,
    current_tip_id: Option<&str>,
) -> Vec<&'a Message> {
    if history.is_empty() {
        return Vec::new();
    }

    let mut parent_ids: HashSet<&MessageId> = HashSet::new();
    for msg in history.values() {
        if let Some(parent_id) = &msg.parent_id {
            parent_ids.insert(parent_id);
        }
    }

    let inferred_tip = history
        .keys()
        .find(|id| !parent_ids.contains(*id))
        .map(ToString::to_string);

    let current_tip_is_leaf = current_tip_id.is_some_and(|id| {
        let message_id = MessageId::new(id.to_string());
        history.contains_key(&message_id) && !parent_ids.contains(&message_id)
    });

    let tip_id = if current_tip_is_leaf {
        current_tip_id.map(|id| MessageId::new(id.to_string()))
    } else {
        inferred_tip.map(MessageId::new)
    };

    let mut chain = Vec::new();
    let mut cursor = tip_id;

    while let Some(message_id) = cursor {
        if let Some(message) = history.get(&message_id) {
            chain.push(message);
            cursor = message.parent_id.clone();
        } else {
            break;
        }
    }

    chain.reverse();
    chain
}

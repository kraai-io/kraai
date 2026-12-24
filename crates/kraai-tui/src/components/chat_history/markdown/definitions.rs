use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use comrak::ResolvedReference;
use comrak::nodes::{
    Node, NodeFootnoteDefinition, NodeLink, NodeLinkReferenceDefinition, NodeValue,
};
use comrak::options::BrokenLinkReference;

use super::pieces::MAX_REFERENCE_BYTES;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(in super::super) enum Label {
    Link(String),
    Footnote(String),
}

/// What a link's label stands for. Nothing depends on what a footnote's label stands for.
#[derive(Clone, Default, PartialEq, Eq)]
pub(in super::super) struct Definition {
    url: String,
    title: String,
}

impl Definition {
    pub(in super::super) fn len(&self) -> usize {
        self.url.len() + self.title.len()
    }
}

/// The first definition of each label.
pub(in super::super) type Definitions = BTreeMap<Label, Definition>;

/// The labels a text refers to without defining them.
#[derive(Default)]
pub(in super::super) struct Mentions {
    labels: Vec<Label>,
    any_footnote: bool,
}

impl Mentions {
    pub(super) fn of_footnotes(source: &str) -> Self {
        let mut mentions = Self::default();
        for (start, opening) in source.match_indices("[^") {
            let rest = source.get(start + opening.len()..).unwrap_or_default();
            let Some(end) = rest.find(['[', ']', '\\', '\n']) else {
                continue;
            };
            let (label, rest) = rest.split_at(end);
            if rest.starts_with(']') {
                mentions.labels.push(Label::Footnote(folded(label)));
            } else {
                mentions.any_footnote = true;
            }
        }
        mentions.tidy();
        mentions
    }

    fn tidy(&mut self) {
        self.labels.sort_unstable();
        self.labels.dedup();
        self.labels.shrink_to_fit();
    }

    pub(in super::super) fn contains(&self, label: &Label) -> bool {
        self.labels.contains(label) || (self.any_footnote && matches!(label, Label::Footnote(_)))
    }

    pub(in super::super) fn is_empty(&self) -> bool {
        self.labels.is_empty() && !self.any_footnote
    }

    pub(in super::super) fn forget(&mut self, settled: &Definitions) {
        self.labels.retain(|label| !settled.contains_key(label));
        self.labels.shrink_to_fit();
    }

    pub(in super::super) fn extend(&mut self, other: Self) {
        self.labels.extend(other.labels);
        self.any_footnote |= other.any_footnote;
        self.tidy();
    }

    pub(super) fn add_links(&mut self, labels: BTreeSet<Label>) {
        self.labels.extend(labels);
        self.tidy();
    }
}

/// What a text used of the definitions from outside it.
#[derive(Default)]
pub(super) struct LookedUp {
    pub(super) labels: BTreeSet<Label>,
    pub(super) bytes: usize,
}

/// Definitions from outside the text being parsed, which come before its own.
#[derive(Clone, Copy)]
pub(in super::super) struct Known<'a>(pub(in super::super) &'a [&'a Definitions]);

impl Known<'_> {
    fn get(&self, label: &Label) -> Option<&Definition> {
        self.0.iter().find_map(|definitions| definitions.get(label))
    }

    pub(super) fn resolve(
        &self,
        reference: &BrokenLinkReference<'_>,
        looked_up: &Mutex<LookedUp>,
    ) -> Option<ResolvedReference> {
        if reference.normalized.is_empty() {
            return None;
        }
        let label = Label::Link(reference.normalized.to_owned());
        let mut looked_up = looked_up.lock().unwrap_or_else(PoisonError::into_inner);
        let found = self.get(&label).filter(|link| {
            looked_up.bytes += link.len();
            looked_up.bytes <= MAX_REFERENCE_BYTES
        });
        looked_up.labels.insert(label);
        drop(looked_up);
        found.map(|link| ResolvedReference::new(link.url.clone(), link.title.clone()))
    }

    /// Replaces what `link` got from a later definition of the same label.
    pub(super) fn correct(&self, link: &mut NodeLink) {
        if let Some(reference) = &link.reference
            && let Some(first) = self.get(&Label::Link(reference.clone()))
        {
            link.url.clone_from(&first.url);
            link.title.clone_from(&first.title);
        }
    }

    /// A line for each mentioned footnote, since comrak only resolves footnotes that the same
    /// text defines.
    pub(super) fn footnotes(&self, mentions: &Mentions) -> String {
        let mut lines = String::new();
        for definitions in self.0 {
            for (label, _) in definitions.range(Label::Footnote(String::new())..) {
                if let Label::Footnote(name) = label
                    && mentions.contains(label)
                {
                    lines.push_str(&footnote_marker(name));
                    lines.push('\n');
                }
            }
        }
        lines
    }
}

/// comrak rejects a plain space in a footnote's name but treats every whitespace character alike.
pub(super) fn footnote_marker(name: &str) -> String {
    format!("[^{}]:", name.replace(' ', "\u{a0}"))
}

pub(super) fn footnote_name(footnote: &NodeFootnoteDefinition) -> String {
    NodeLinkReferenceDefinition::new(&footnote.name, "", "").label
}

pub(super) fn definition(node: Node<'_>) -> Option<(Label, Definition)> {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "no other node defines a label"
    )]
    match &node.data().value {
        NodeValue::LinkReferenceDefinition(link) => Some((
            Label::Link(link.normalized_label.clone()),
            Definition {
                url: link.url.clone(),
                title: link.title.clone(),
            },
        )),
        NodeValue::FootnoteDefinition(footnote) => Some((
            Label::Footnote(folded(&footnote.name)),
            Definition::default(),
        )),
        _ => None,
    }
}

fn folded(label: &str) -> String {
    NodeLinkReferenceDefinition::new(label, "", "").normalized_label
}

#[cfg(test)]
mod tests;

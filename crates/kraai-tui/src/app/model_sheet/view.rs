use kraai_types::{MAX_CONTEXT_OPTION_ID, ModelOptionDefinition, ModelOptionKind};

use super::super::AppState;
use super::super::model_options::{
    active_options, chosen_choice, inline_option, model_option_choices, summarize_options,
};
use super::super::ui::fit;
use crate::components::display_width;

pub(in crate::app) const NAME_COLUMN: u16 = 2;
pub(in crate::app) const TAG: &str = "current";
const PAD: usize = 3;
const SHORTEST_NAME: usize = 8;

pub(in crate::app) enum Row {
    Blank,
    Heading(String),
    Model { name: String, current: bool },
}

#[derive(Default)]
pub(in crate::app) struct Side {
    pub(in crate::app) option: Option<String>,
    pub(in crate::app) items: Vec<SideItem>,
    pub(in crate::app) chosen: usize,
    pub(in crate::app) column: u16,
    pub(in crate::app) detail_column: u16,
    width: usize,
}

pub(in crate::app) struct SideItem {
    pub(in crate::app) id: String,
    pub(in crate::app) label: String,
    pub(in crate::app) detail: String,
}

pub(in crate::app) struct PickerView {
    pub(in crate::app) rows: Vec<Row>,
    pub(in crate::app) row: usize,
    pub(in crate::app) sides: [Side; 2],
    pub(in crate::app) extra: String,
    pub(in crate::app) column: usize,
    name_width: usize,
}

/// How many rows of a looping list show above and below the middle one, so that none shows twice.
pub(in crate::app) fn reach(count: usize, limit: usize) -> (usize, usize) {
    (
        (count.saturating_sub(1) / 2).min(limit),
        (count / 2).min(limit),
    )
}

impl PickerView {
    /// The left edge and the width of the bar in each column.
    pub(in crate::app) fn bars(&self) -> [(u16, u16); 3] {
        let [efforts, limits] = &self.sides;
        [
            (NAME_COLUMN, self.name_width),
            (efforts.column, efforts.width),
            (limits.column, limits.width),
        ]
        .map(|(column, width)| (column - 1, u16::try_from(width + 2).unwrap_or(u16::MAX)))
    }

    pub(in crate::app) fn detail_end(&self) -> u16 {
        let [_, limits] = &self.sides;
        let widest = limits
            .items
            .iter()
            .map(|item| display_width(&item.detail))
            .max()
            .unwrap_or(0);
        limits
            .detail_column
            .saturating_add(u16::try_from(widest).unwrap_or(u16::MAX))
    }

    pub(super) fn selectable(&self, column: usize) -> bool {
        match column.checked_sub(1) {
            None => true,
            Some(side) => self
                .sides
                .get(side)
                .is_some_and(|side| side.option.is_some()),
        }
    }

    pub(in crate::app) fn texts(&self) -> impl Iterator<Item = &str> {
        let rows = self.rows.iter().filter_map(|row| match row {
            Row::Blank => None,
            Row::Heading(name) | Row::Model { name, .. } => Some(name.as_str()),
        });
        let sides = self
            .sides
            .iter()
            .flat_map(|side| &side.items)
            .flat_map(|item| [item.label.as_str(), item.detail.as_str()]);
        rows.chain(sides).chain([self.extra.as_str()])
    }
}

fn context_option(model: &kraai_runtime::Model) -> Option<&ModelOptionDefinition> {
    model.options.iter().find(|option| {
        option.id == MAX_CONTEXT_OPTION_ID && matches!(option.kind, ModelOptionKind::Choice { .. })
    })
}

fn details(option: &ModelOptionDefinition, id: &str) -> String {
    match &option.kind {
        ModelOptionKind::Choice { choices } => choices
            .iter()
            .find(|choice| choice.id == id)
            .and_then(|choice| choice.description.clone())
            .unwrap_or_default(),
        ModelOptionKind::Boolean { .. } | ModelOptionKind::Integer { .. } => String::new(),
    }
}

fn side(option: &ModelOptionDefinition, values: &kraai_types::ModelOptionValues) -> Side {
    let choices = model_option_choices(option);
    let chosen = chosen_choice(option, &choices, values.get(&option.id)).unwrap_or(0);
    Side {
        option: Some(option.id.clone()),
        chosen: choices.len().saturating_sub(chosen + 1),
        items: choices
            .into_iter()
            .rev()
            .map(|(id, label)| SideItem {
                detail: if option.id == MAX_CONTEXT_OPTION_ID {
                    details(option, &id)
                } else {
                    String::new()
                },
                id,
                label,
            })
            .collect(),
        ..Side::default()
    }
}

pub(in crate::app) fn in_picker(option: &ModelOptionDefinition, effort: Option<&str>) -> bool {
    option.id == MAX_CONTEXT_OPTION_ID || Some(option.id.as_str()) == effort
}

impl AppState {
    pub(in crate::app) fn picker_view(&self) -> Option<PickerView> {
        let models = self.filtered_models();
        let highlighted = self.sheet.index.min(models.len().checked_sub(1)?);
        let mut rows = Vec::new();
        let mut row = 0;
        let mut heading = None;
        let (mut name_width, mut effort_width, mut limit_width) = (0, 0, 0);
        for (index, (provider, model)) in models.iter().enumerate() {
            if heading != Some(*provider) {
                heading = Some(*provider);
                rows.push(Row::Blank);
                rows.push(Row::Heading((*provider).to_owned()));
            }
            if index == highlighted {
                row = rows.len();
            }
            let current = self.is_current_model(provider, &model.id);
            let tag = if current { 1 + TAG.len() } else { 0 };
            name_width = name_width.max(display_width(&model.name) + tag);
            rows.push(Row::Model {
                name: model.name.clone(),
                current,
            });
            for option in &model.options {
                let width = model_option_choices(option)
                    .iter()
                    .map(|(_, label)| display_width(label))
                    .max()
                    .unwrap_or(0);
                if option.id == MAX_CONTEXT_OPTION_ID {
                    limit_width = limit_width.max(width);
                } else if option.id == kraai_types::REASONING_EFFORT_OPTION_ID {
                    effort_width = effort_width.max(width);
                }
            }
            if let Some(limit) = model.max_context {
                limit_width = limit_width.max(kraai_types::compact_tokens(limit).len());
            }
        }
        let effort_room = if effort_width > 0 {
            effort_width + PAD
        } else {
            0
        };
        let screen = usize::from(self.sheet.body.get().width);
        if screen > 0 {
            let taken = usize::from(NAME_COLUMN) + PAD + effort_room + limit_width + 1;
            name_width = name_width.min(screen.saturating_sub(taken).max(SHORTEST_NAME));
            for row in &mut rows {
                if let Row::Model { name, current } = row {
                    let tag = 1 + TAG.len();
                    let shortest = display_width(name).min(SHORTEST_NAME);
                    *current &= name_width >= shortest + tag;
                    *name = fit(name, name_width - if *current { tag } else { 0 });
                }
            }
        }
        let (provider, model) = models.get(highlighted)?;
        let values = self.model_option_values(provider, &model.id);
        let effort = inline_option(model, &values);
        let mut efforts = effort
            .map(|option| side(option, &values))
            .unwrap_or_default();
        let mut limits = match context_option(model) {
            Some(option) => side(option, &values),
            None => Side {
                items: vec![SideItem {
                    id: String::new(),
                    label: model
                        .max_context
                        .map(kraai_types::compact_tokens)
                        .unwrap_or_default(),
                    detail: model.price.clone().unwrap_or_default(),
                }],
                ..Side::default()
            },
        };
        let column = |value: usize| u16::try_from(value).unwrap_or(u16::MAX);
        let mut left = usize::from(NAME_COLUMN) + name_width + PAD;
        efforts.column = column(left);
        efforts.width = effort_width;
        left += effort_room;
        limits.column = column(left);
        limits.width = limit_width;
        limits.detail_column = column(left + limit_width + PAD);
        let effort = effort.map(|option| option.id.as_str());
        let mut view = PickerView {
            rows,
            row,
            sides: [efforts, limits],
            extra: summarize_options(
                active_options(model, &values).filter(|option| !in_picker(option, effort)),
                &values,
            ),
            column: 0,
            name_width,
        };
        if view.selectable(self.sheet.column) {
            view.column = self.sheet.column;
        }
        Some(view)
    }
}

#[cfg(test)]
mod tests;

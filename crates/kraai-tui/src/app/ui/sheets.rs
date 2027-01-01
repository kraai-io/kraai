use crate::app::types::UiMode;
use kraai_types::ModelOptionKind;

use super::super::AppState;
use super::super::model_options::{
    active_options, chosen_choice, model_option_choices, option_value_label,
};
use super::sheet::{Note, Sheet, SheetItem, SheetRow, Tone};

mod agent;
mod mcp;
pub(super) mod models;
mod provider_config;
mod providers;
mod sessions;

pub(super) fn active(state: &AppState) -> Option<Sheet> {
    match state.mode {
        UiMode::Chat => commands(state),
        UiMode::Model => None,
        UiMode::ModelSettings => Some(model_settings(state)),
        UiMode::Agent => Some(agent::agents(state)),
        UiMode::Mcp => Some(mcp::mcp(state)),
        UiMode::Providers => Some(providers::providers(state)),
        UiMode::Sessions => Some(sessions::sessions(state)),
    }
}

pub(super) fn hints(state: &AppState) -> Option<String> {
    match state.mode {
        UiMode::Chat if !state.command_matches().is_empty() => {
            Some(String::from("tab or ↑↓ select · enter run · esc dismiss"))
        }
        UiMode::ModelSettings => {
            let target = state.sheet.model_settings.as_ref()?;
            let types_a_number = state.model_settings_view().is_some_and(|(model, values)| {
                active_options(model, &values)
                    .nth(state.sheet.index)
                    .is_some_and(|option| matches!(option.kind, ModelOptionKind::Integer { .. }))
            });
            let enter = if !state.sheet.query.as_str().trim().is_empty() {
                "set"
            } else if state.is_current_model(&target.provider_id, &target.model_id) {
                "done"
            } else {
                "use"
            };
            let change = if types_a_number {
                "type a number"
            } else {
                "←→ change"
            };
            Some(format!(
                "tab or ↑↓ select · {change} · enter {enter} · esc back"
            ))
        }
        UiMode::Agent => Some(String::from("tab or ↑↓ select · enter use · esc close")),
        UiMode::Providers => Some(providers::hints(state)),
        UiMode::Mcp if state.mcp.open.is_some() => Some(String::from(
            "tab or ↑↓ select · enter run · ctrl+r refresh · esc back",
        )),
        UiMode::Mcp => Some(String::from(
            "tab or ↑↓ select · enter open · ctrl+r refresh · esc close",
        )),
        UiMode::Sessions if state.sheet.armed => Some(String::from(
            "del delete this session · any other key keeps it",
        )),
        UiMode::Sessions => Some(String::from(
            "tab or ↑↓ select · enter open · del delete · esc close",
        )),
        UiMode::Chat | UiMode::Model => None,
    }
}

fn commands(state: &AppState) -> Option<Sheet> {
    let matches = state.command_matches();
    if matches.is_empty() {
        return None;
    }
    Some(Sheet {
        caption: String::from("commands"),
        count: String::new(),
        rows: matches
            .into_iter()
            .map(|command| {
                SheetRow::Item(SheetItem {
                    label: format!("/{}", command.name),
                    detail: command.description.to_owned(),
                    ..SheetItem::default()
                })
            })
            .collect(),
        selected: state.sheet.index,
        empty: String::new(),
        notes: Vec::new(),
    })
}

fn model_settings(state: &AppState) -> Sheet {
    let Some((model, values)) = state.model_settings_view() else {
        return Sheet {
            caption: state
                .sheet
                .model_settings
                .as_ref()
                .map(|target| target.model_id.clone())
                .unwrap_or_default(),
            count: String::new(),
            rows: Vec::new(),
            selected: 0,
            empty: String::from("This model is no longer available"),
            notes: notice(state),
        };
    };
    let options: Vec<_> = active_options(model, &values).collect();
    let rows = options
        .iter()
        .map(|option| {
            let value = values.get(&option.id);
            let choices = model_option_choices(option);
            SheetRow::Item(SheetItem {
                label: option.label.clone(),
                value: if choices.is_empty() {
                    option_value_label(option, value)
                } else {
                    String::new()
                },
                chosen: chosen_choice(option, &choices, value),
                choices: choices.into_iter().map(|(_, label)| label).collect(),
                detail: option.description.clone().unwrap_or_default(),
                meta: match option.kind {
                    ModelOptionKind::Integer {
                        min: Some(min),
                        max: Some(max),
                    } => format!("{min} to {max}"),
                    ModelOptionKind::Integer {
                        min: Some(min),
                        max: None,
                    } => format!("{min} or more"),
                    ModelOptionKind::Integer {
                        min: None,
                        max: Some(max),
                    } => format!("up to {max}"),
                    ModelOptionKind::Integer {
                        min: None,
                        max: None,
                    }
                    | ModelOptionKind::Choice { .. }
                    | ModelOptionKind::Boolean { .. } => String::new(),
                },
                waiting: value.is_none() && option.required,
                ..SheetItem::default()
            })
        })
        .collect();
    Sheet {
        caption: model.name.clone(),
        count: plural(options.len(), "setting"),
        rows,
        selected: state.sheet.index,
        empty: format!("{} has no settings", model.name),
        notes: notice(state),
    }
}

fn notice(state: &AppState) -> Vec<Note> {
    state
        .sheet
        .feedback
        .iter()
        .map(|feedback| Note::new(feedback, Tone::Plain))
        .chain(
            state
                .sheet
                .notice
                .iter()
                .map(|notice| Note::new(notice, Tone::Danger)),
        )
        .collect()
}

fn age(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..60 => (seconds, 's'),
        60..3600 => (seconds / 60, 'm'),
        3600..86400 => (seconds / 3600, 'h'),
        _ => (seconds / 86400, 'd'),
    };
    format!("{count:>2}{unit}")
}

fn plural(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests;

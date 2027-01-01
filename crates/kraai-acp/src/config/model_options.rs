use agent_client_protocol::{Result, v1::schema as acp};
use kraai_runtime::RuntimeHandle;
use kraai_types::{
    MAX_CONTEXT_OPTION_ID, ModelOptionDefinition, ModelOptionKind, ModelOptionValue,
    ModelOptionValues, ModelRequestPatch, REASONING_EFFORT_OPTION_ID, SERVICE_TIER_OPTION_ID,
};

use crate::{error, transport::ClientFeatures};

// T3 Code gives options with these ids their own controls.
const CLIENT_IDS: [(&str, &str); 3] = [
    (MAX_CONTEXT_OPTION_ID, "contextWindow"),
    (SERVICE_TIER_OPTION_ID, "serviceTier"),
    ("mode:fast", "fastMode"),
];
const STANDARD_TIER: &str = "default";

pub(super) fn option_id(config_id: &str) -> Option<&str> {
    CLIENT_IDS
        .iter()
        .find(|(_, client)| *client == config_id)
        .map(|(id, _)| *id)
        .or_else(|| config_id.strip_prefix("option:"))
}

fn config_id(option_id: &str) -> String {
    CLIENT_IDS
        .iter()
        .find(|(id, _)| *id == option_id)
        .map_or_else(
            || format!("option:{option_id}"),
            |(_, client)| (*client).to_owned(),
        )
}

pub(super) fn configurable<'a>(
    definitions: &'a [ModelOptionDefinition],
    values: &ModelOptionValues,
) -> Vec<&'a ModelOptionDefinition> {
    let mut options = definitions
        .iter()
        .filter(|option| option.is_active(values))
        .collect::<Vec<_>>();
    options.sort_by_key(|option| match option.id.as_str() {
        REASONING_EFFORT_OPTION_ID => 0,
        MAX_CONTEXT_OPTION_ID => 1,
        _ => 2,
    });
    options
}

pub(super) fn model_option(
    option: &ModelOptionDefinition,
    value: Option<&ModelOptionValue>,
    client: ClientFeatures,
) -> acp::SessionConfigOption {
    let id = config_id(&option.id);
    let name = option_name(option);
    let category = if option.id == REASONING_EFFORT_OPTION_ID {
        acp::SessionConfigOptionCategory::ThoughtLevel
    } else {
        acp::SessionConfigOptionCategory::ModelConfig
    };
    let value = value.cloned().or_else(|| unset_value(option));
    let configured = if let Some(ModelOptionValue::Boolean(on)) = value
        && client.boolean_options
        && (option.required || unset_value(option).is_some())
    {
        acp::SessionConfigOption::boolean(id, name, on)
    } else {
        let mut choices: Vec<_> = unset_choice(option, value.as_ref()).into_iter().collect();
        choices.extend(value_choices(option, value.as_ref()));
        let selected = value
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| choices.first().map(|choice| choice.value.0.to_string()))
            .unwrap_or_default();
        acp::SessionConfigOption::select(id, name, selected, choices)
    };
    configured
        .description(option.description.clone())
        .category(category)
}

fn option_name(option: &ModelOptionDefinition) -> String {
    if option.id == REASONING_EFFORT_OPTION_ID {
        "Reasoning".into()
    } else if option.id.starts_with("mode:") {
        format!("{} mode", capitalized(&option.label))
    } else {
        option.label.clone()
    }
}

fn unset_value(option: &ModelOptionDefinition) -> Option<ModelOptionValue> {
    if let Some(choice) = option.default_choice() {
        return Some(ModelOptionValue::Choice(choice.id.clone()));
    }
    let same_as_off = !option.required
        && option.binding.is_none()
        && matches!(&option.kind, ModelOptionKind::Boolean { disabled, .. }
            if *disabled == ModelRequestPatch::default());
    same_as_off.then_some(ModelOptionValue::Boolean(false))
}

fn unset_choice(
    option: &ModelOptionDefinition,
    value: Option<&ModelOptionValue>,
) -> Option<acp::SessionConfigSelectOption> {
    let (id, name) = if option.required {
        if value.is_some() {
            return None;
        }
        ("", "Choose a value")
    } else if unset_value(option).is_some() {
        return None;
    } else if option.id == SERVICE_TIER_OPTION_ID && !has_choice(option, STANDARD_TIER) {
        (STANDARD_TIER, "Standard")
    } else {
        ("", "Default")
    };
    Some(acp::SessionConfigSelectOption::new(id, name))
}

fn has_choice(option: &ModelOptionDefinition, id: &str) -> bool {
    match &option.kind {
        ModelOptionKind::Choice { choices } => choices.iter().any(|choice| choice.id == id),
        ModelOptionKind::Boolean { .. } | ModelOptionKind::Integer { .. } => false,
    }
}

fn value_choices(
    option: &ModelOptionDefinition,
    value: Option<&ModelOptionValue>,
) -> Vec<acp::SessionConfigSelectOption> {
    let mut choices: Vec<_> = match &option.kind {
        ModelOptionKind::Choice { choices } => choices
            .iter()
            .map(|choice| {
                acp::SessionConfigSelectOption::new(choice.id.clone(), choice_name(&choice.label))
                    .description(choice.description.clone())
            })
            .collect(),
        ModelOptionKind::Boolean { .. } => vec![
            acp::SessionConfigSelectOption::new("false", "Off"),
            acp::SessionConfigSelectOption::new("true", "On"),
        ],
        ModelOptionKind::Integer { .. } => Vec::new(),
    };
    if let Some(value) = value.map(ToString::to_string)
        && choices
            .iter()
            .all(|choice| choice.value.0.as_ref() != value)
    {
        choices.push(acp::SessionConfigSelectOption::new(value.clone(), value));
    }
    choices
}

fn choice_name(label: &str) -> String {
    match label {
        "xhigh" => "Extra High".into(),
        _ => capitalized(label),
    }
}

fn capitalized(label: &str) -> String {
    let mut characters = label.chars();
    characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default()
}

pub(crate) async fn set_model_option(
    runtime: &RuntimeHandle,
    session_id: &kraai_types::SessionId,
    id: &str,
    input: &str,
) -> Result<()> {
    let models = runtime.list_models().await.map_err(error::runtime)?;
    let mut selected =
        crate::session::selected_model_with_models(runtime, session_id, &models).await?;
    let model = models
        .get(&selected.provider)
        .and_then(|models| models.iter().find(|model| model.id == selected.model))
        .ok_or_else(|| error::invalid("Selected model is unavailable"))?;
    let clears_tier = id == SERVICE_TIER_OPTION_ID
        && input == STANDARD_TIER
        && !model
            .options
            .iter()
            .any(|option| option.id == id && has_choice(option, input));
    let input = if clears_tier { "" } else { input };
    selected.options = kraai_types::parse_model_option_assignments(
        &model.options,
        &[format!("{id}={input}")],
        selected.options,
    )
    .map_err(error::invalid)?;
    runtime
        .set_session_model(session_id.clone(), selected.selection()?)
        .await
        .map_err(error::runtime)
}

#[cfg(test)]
mod tests;

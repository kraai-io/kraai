use std::collections::{BTreeMap, HashMap};

use agent_client_protocol::{Result, v1::schema as acp};
use kraai_runtime::RuntimeHandle;
use kraai_types::SessionId;

use crate::{error, session::Model, transport::ClientFeatures};

mod model_options;
pub(crate) use model_options::set_model_option;
use model_options::{configurable, model_option, option_id};

#[cfg(test)]
mod tests;

pub(crate) async fn options(
    runtime: &RuntimeHandle,
    session_id: &SessionId,
    client: ClientFeatures,
) -> Result<Vec<acp::SessionConfigOption>> {
    let providers = runtime.list_models().await.map_err(error::runtime)?;
    options_with_models(runtime, session_id, &providers, client).await
}

pub(crate) async fn options_with_models(
    runtime: &RuntimeHandle,
    session_id: &SessionId,
    providers: &HashMap<String, Vec<kraai_runtime::Model>>,
    client: ClientFeatures,
) -> Result<Vec<acp::SessionConfigOption>> {
    let selected =
        crate::session::selected_model_with_models(runtime, session_id, providers).await?;
    let model_options = providers
        .get(&selected.provider)
        .and_then(|models| models.iter().find(|model| model.id == selected.model))
        .map(|model| model.options.as_slice())
        .unwrap_or_default();
    let providers: BTreeMap<_, _> = providers.iter().collect();
    let mut named = HashMap::<&str, usize>::new();
    for model in providers.values().copied().flatten() {
        *named.entry(&model.name).or_default() += 1;
    }
    let mut choices = Vec::new();
    for (provider, models) in &providers {
        let mut models: Vec<_> = models.iter().collect();
        models.sort_by(|a, b| a.id.cmp(&b.id));
        for model in models {
            let id = Model {
                provider: (*provider).clone(),
                model: model.id.clone(),
                options: Default::default(),
            }
            .id();
            let name = if named
                .get(model.name.as_str())
                .is_some_and(|count| *count > 1)
            {
                format!("{provider} / {}", model.name)
            } else {
                model.name.clone()
            };
            choices.push(acp::SessionConfigSelectOption::new(id, name));
        }
    }
    let profiles = runtime
        .list_agent_profiles(session_id.clone())
        .await
        .map_err(error::runtime)?;
    let selected_profile = profiles
        .selected_profile_id
        .ok_or_else(|| error::internal("Session has no selected profile"))?;
    let profile_choices = profiles
        .profiles
        .into_iter()
        .map(|profile| {
            acp::SessionConfigSelectOption::new(profile.id, profile.display_name)
                .description(profile.description)
        })
        .collect::<Vec<_>>();
    let mut config = vec![
        acp::SessionConfigOption::select("model", "Model", selected.id(), choices)
            .category(acp::SessionConfigOptionCategory::Model),
    ];
    config.extend(
        configurable(model_options, &selected.options)
            .into_iter()
            .map(|option| model_option(option, selected.options.get(&option.id), client)),
    );
    config.push(
        acp::SessionConfigOption::select(
            "profile",
            "Agent profile",
            selected_profile,
            profile_choices,
        )
        .category(acp::SessionConfigOptionCategory::Mode),
    );
    Ok(config)
}

pub(crate) async fn set(
    runtime: &RuntimeHandle,
    session_id: &SessionId,
    config_id: &str,
    value: acp::SessionConfigOptionValue,
    client: ClientFeatures,
) -> Result<Vec<acp::SessionConfigOption>> {
    if let Some(id) = option_id(config_id) {
        let input = match value {
            acp::SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
            acp::SessionConfigOptionValue::Boolean { value } => value.to_string(),
            _ => return Err(error::invalid("Unsupported option value")),
        };
        set_model_option(runtime, session_id, id, &input).await?;
        return options(runtime, session_id, client).await;
    }
    let acp::SessionConfigOptionValue::ValueId { value } = value else {
        return Err(error::invalid("Configuration value must be a string"));
    };
    match config_id {
        "model" => {
            let providers = runtime.list_models().await.map_err(error::runtime)?;
            let current =
                crate::session::selected_model_with_models(runtime, session_id, &providers).await?;
            let mut selected = providers
                .iter()
                .flat_map(|(provider, models)| {
                    models.iter().map(move |model| Model {
                        provider: provider.clone(),
                        model: model.id.clone(),
                        options: Default::default(),
                    })
                })
                .find(|model| model.id() == value.0.as_ref())
                .ok_or_else(|| error::invalid("Unknown model"))?;
            if current.provider == selected.provider && current.model == selected.model {
                selected.options = current.options;
            }
            selected.reconcile(&providers);
            runtime
                .set_session_model(session_id.clone(), selected.selection()?)
                .await
                .map_err(error::runtime)?;
            options(runtime, session_id, client).await
        }
        "profile" => {
            runtime
                .set_session_profile(session_id.clone(), value.0.to_string())
                .await
                .map_err(error::runtime)?;
            options(runtime, session_id, client).await
        }
        _ => Err(error::invalid("Unknown configuration option")),
    }
}

pub(crate) fn notify(
    connection: &crate::transport::Connection,
    id: acp::SessionId,
    config: Vec<acp::SessionConfigOption>,
) -> Result<()> {
    connection.send_notification(acp::SessionNotification::new(
        id,
        acp::SessionUpdate::ConfigOptionUpdate(acp::ConfigOptionUpdate::new(config)),
    ))
}

use std::collections::{BTreeMap, BTreeSet};

use kraai_types::{
    ModelOptionChoice, ModelOptionCondition, ModelOptionDefinition, ModelOptionKind,
    ModelOptionValue, ModelOptionValues, ModelRequestPatch,
    REASONING_TOGGLE_OPTION_ID as REASONING_TOGGLE, THINKING_OFF,
};
use serde::{Deserialize, Serialize};

use crate::ModelOptionsProtocol;

const REASONING_BUDGET: &str = "reasoning_budget";

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DiscoveredModelOptions {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ModelOptionDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_options: Option<Vec<ReasoningOption>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    experimental: Option<ExperimentalOptions>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ReasoningOption {
    Effort {
        values: Vec<Option<String>>,
    },
    Toggle,
    BudgetTokens {
        min: Option<i64>,
        max: Option<i64>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ExperimentalOptions {
    #[serde(default)]
    modes: BTreeMap<String, CatalogMode>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CatalogMode {
    #[serde(default)]
    provider: ModelRequestPatch,
}

impl CatalogMode {
    fn service_tier(&self) -> Option<&str> {
        let ModelRequestPatch { body, headers } = &self.provider;
        (headers.is_empty() && body.len() == 1)
            .then(|| body.get("service_tier")?.as_str())
            .flatten()
    }
}

impl DiscoveredModelOptions {
    pub(crate) fn reasoning_only(&self) -> Self {
        Self {
            reasoning_options: self.reasoning_options.clone(),
            ..Self::default()
        }
    }

    pub fn definitions(&self, protocol: ModelOptionsProtocol) -> Vec<ModelOptionDefinition> {
        self.definitions_with_reasoning_levels(protocol, [])
    }

    pub fn definitions_with_reasoning_levels(
        &self,
        protocol: ModelOptionsProtocol,
        levels: impl IntoIterator<Item = String>,
    ) -> Vec<ModelOptionDefinition> {
        self.definitions_with_fallback(protocol, levels, &Self::default())
    }

    pub fn definitions_with_fallback(
        &self,
        protocol: ModelOptionsProtocol,
        levels: impl IntoIterator<Item = String>,
        fallback: &Self,
    ) -> Vec<ModelOptionDefinition> {
        let mut options = fallback.generated_definitions(protocol);
        let levels = levels.into_iter().collect::<Vec<_>>();
        if !levels.is_empty() {
            let effort = crate::reasoning_effort_option(protocol, levels);
            options.insert(effort.id.clone(), effort);
        }
        options.extend(self.generated_definitions(protocol));
        let mut explicit = BTreeSet::new();
        for definition in fallback.options.iter().chain(&self.options) {
            explicit.insert(definition.id.as_str());
            options.insert(definition.id.clone(), definition.clone());
        }
        let discovered_toggle = options
            .get(REASONING_TOGGLE)
            .is_some_and(|definition| matches!(definition.kind, ModelOptionKind::Boolean { .. }));
        for option in crate::optional_reasoning_options(protocol) {
            options.entry(option.id.clone()).or_insert(option);
        }
        let effort_id = kraai_types::REASONING_EFFORT_OPTION_ID;
        let toggle_has_dependents = options.values().any(|definition| {
            definition
                .active_when
                .as_ref()
                .is_some_and(|condition| condition.option == REASONING_TOGGLE)
        });
        let mergeable = !toggle_has_dependents
            && !explicit.contains(REASONING_TOGGLE)
            && !explicit.contains(effort_id);
        let levels = mergeable
            .then(|| thinking_levels(options.get(REASONING_TOGGLE)?, options.get(effort_id)?))
            .flatten();
        if let Some(levels) = levels {
            options.remove(REASONING_TOGGLE);
            options.insert(levels.id.clone(), levels);
            if !explicit.contains(REASONING_BUDGET)
                && let Some(budget) = options.get_mut(REASONING_BUDGET)
            {
                budget.required = false;
            }
        } else if discovered_toggle {
            for id in [kraai_types::REASONING_EFFORT_OPTION_ID, REASONING_BUDGET] {
                if !explicit.contains(id)
                    && let Some(definition) = options.get_mut(id)
                {
                    definition.active_when = Some(ModelOptionCondition {
                        option: REASONING_TOGGLE.into(),
                        value: ModelOptionValue::Boolean(true),
                    });
                }
            }
        }
        options.into_values().collect()
    }

    fn generated_definitions(
        &self,
        protocol: ModelOptionsProtocol,
    ) -> BTreeMap<String, ModelOptionDefinition> {
        let mut options = BTreeMap::new();
        for option in self.reasoning_options.iter().flatten() {
            let definition = match option {
                ReasoningOption::Effort { values } => {
                    let values = values.iter().flatten().cloned().collect::<Vec<_>>();
                    (!values.is_empty()).then(|| crate::reasoning_effort_option(protocol, values))
                }
                ReasoningOption::Toggle => crate::reasoning_toggle_option(protocol),
                ReasoningOption::BudgetTokens { min, max } => {
                    crate::reasoning_budget_option(protocol, *min, *max)
                }
                ReasoningOption::Unknown => None,
            };
            if let Some(definition) = definition {
                options.insert(definition.id.clone(), definition);
            }
        }
        let mut tiers = Vec::new();
        for (id, mode) in self
            .experimental
            .iter()
            .flat_map(|experimental| &experimental.modes)
        {
            if let Some(tier) = mode.service_tier() {
                if tiers
                    .iter()
                    .all(|known: &ModelOptionChoice| known.id != tier)
                {
                    tiers.push(ModelOptionChoice {
                        id: tier.to_owned(),
                        label: id.clone(),
                        description: None,
                        patch: ModelRequestPatch::default(),
                    });
                }
                continue;
            }
            let definition = ModelOptionDefinition {
                id: format!("mode:{id}"),
                label: id.clone(),
                description: None,
                required: false,
                active_when: None,
                binding: None,
                kind: ModelOptionKind::Boolean {
                    enabled: mode.provider.clone(),
                    disabled: ModelRequestPatch::default(),
                },
            };
            options.insert(definition.id.clone(), definition);
        }
        if let Some(speed) = crate::service_tier_option(tiers) {
            options.insert(speed.id.clone(), speed);
        }
        options
    }
}

fn thinking_levels(
    toggle: &ModelOptionDefinition,
    effort: &ModelOptionDefinition,
) -> Option<ModelOptionDefinition> {
    let ModelOptionKind::Boolean { .. } = toggle.kind else {
        return None;
    };
    let ModelOptionKind::Choice { choices } = &effort.kind else {
        return None;
    };
    let both = [toggle.clone(), effort.clone()];
    let patch = |thinking: bool, level: Option<&str>| {
        let mut values =
            ModelOptionValues::from([(toggle.id.clone(), ModelOptionValue::Boolean(thinking))]);
        if let Some(level) = level {
            values.insert(effort.id.clone(), ModelOptionValue::Choice(level.into()));
        }
        crate::model_options::effects_patch(&both, &values).ok()
    };
    let mut levels = vec![ModelOptionChoice {
        id: THINKING_OFF.into(),
        label: THINKING_OFF.into(),
        description: None,
        patch: patch(false, None)?,
    }];
    for choice in choices.iter().filter(|choice| choice.id != THINKING_OFF) {
        levels.push(ModelOptionChoice {
            patch: patch(true, Some(&choice.id))?,
            ..choice.clone()
        });
    }
    Some(ModelOptionDefinition {
        required: false,
        active_when: None,
        binding: None,
        kind: ModelOptionKind::Choice { choices: levels },
        ..effort.clone()
    })
}

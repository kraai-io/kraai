use super::{
    MAX_CONTEXT_OPTION_ID, ModelOptionChoice, ModelOptionDefinition, ModelOptionKind,
    ModelOptionValue, ModelOptionValues,
};

impl ModelOptionDefinition {
    pub fn default_choice(&self) -> Option<&ModelOptionChoice> {
        match &self.kind {
            ModelOptionKind::Choice { choices } if self.id == MAX_CONTEXT_OPTION_ID => {
                choices.first()
            }
            ModelOptionKind::Choice { .. }
            | ModelOptionKind::Boolean { .. }
            | ModelOptionKind::Integer { .. } => None,
        }
    }
}

pub fn context_limit(
    definitions: &[ModelOptionDefinition],
    values: &ModelOptionValues,
    max_context: Option<usize>,
) -> Option<usize> {
    definitions
        .iter()
        .find(|definition| definition.id == MAX_CONTEXT_OPTION_ID)
        .and_then(|definition| match values.get(&definition.id) {
            Some(ModelOptionValue::Choice(tokens)) => tokens.parse().ok(),
            Some(ModelOptionValue::Integer(tokens)) => usize::try_from(*tokens).ok(),
            Some(ModelOptionValue::Boolean(_)) => None,
            None => definition.default_choice()?.id.parse().ok(),
        })
        .or(max_context)
}

pub fn compact_tokens(tokens: usize) -> String {
    if tokens >= 1_000_000 {
        let hundredths = tokens.saturating_add(5_000) / 10_000;
        let amount = format!("{}.{:02}", hundredths / 100, hundredths % 100);
        format!("{}M", amount.trim_end_matches('0').trim_end_matches('.'))
    } else if tokens >= 1000 {
        format!("{}k", tokens / 1000)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
mod tests;

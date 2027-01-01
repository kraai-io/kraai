use kraai_types::{
    MAX_CONTEXT_OPTION_ID, ModelOptionChoice, ModelOptionDefinition, ModelOptionKind,
    ModelRequestPatch, TokenRates, TokenUsage, Usd, compact_tokens,
};
use serde_json::Value;

const CONTEXT_OVER_200K: u64 = 200_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatalogCost {
    pub(super) base: Option<TokenRates>,
    pub(super) tiers: Vec<CostTier>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CostTier {
    pub(super) size: u64,
    pub(super) rates: Option<TokenRates>,
}

impl CatalogCost {
    pub(crate) fn from_models_dev(cost: &Value) -> Option<Self> {
        let object = cost.as_object()?;
        if object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "input"
                    | "output"
                    | "cache_read"
                    | "cache_write"
                    | "reasoning"
                    | "input_audio"
                    | "output_audio"
                    | "tiers"
                    | "context_over_200k"
            )
        }) {
            return None;
        }
        let tiers = match (object.get("tiers"), object.get("context_over_200k")) {
            (Some(tiers), _) => tiers
                .as_array()?
                .iter()
                .map(|entry| {
                    let tier = entry.get("tier")?.as_object()?;
                    if tier
                        .keys()
                        .any(|key| !matches!(key.as_str(), "type" | "size"))
                        || tier
                            .get("type")
                            .is_some_and(|value| value.as_str() != Some("context"))
                    {
                        return None;
                    }
                    Some(CostTier {
                        size: tier.get("size")?.as_u64()?,
                        rates: rates(entry),
                    })
                })
                .collect::<Option<_>>()?,
            (None, Some(tier)) => vec![CostTier {
                size: CONTEXT_OVER_200K,
                rates: rates(tier),
            }],
            (None, None) => Vec::new(),
        };
        Some(Self {
            base: rates(cost),
            tiers,
        })
    }

    fn steps(&self, max_context: usize) -> Vec<(usize, Option<&TokenRates>)> {
        let mut steps = self
            .tiers
            .iter()
            .filter_map(|tier| Some((usize::try_from(tier.size).ok()?, tier.rates.as_ref())))
            .filter(|(size, _)| (1..max_context).contains(size))
            .collect::<Vec<_>>();
        steps.sort_by_key(|(size, _)| *size);
        steps.dedup_by_key(|(size, _)| *size);
        steps
    }

    pub(crate) fn price(&self, max_context: Option<usize>) -> Option<String> {
        let steps = self.steps(max_context.unwrap_or(0));
        let (past, rates) = match steps.last() {
            Some((size, rates)) => (Some(*size), *rates),
            None => (None, self.base.as_ref()),
        };
        rates.map(|rates| price(rates, past))
    }

    pub(crate) fn max_context_option(&self, max_context: usize) -> Option<ModelOptionDefinition> {
        let steps = self.steps(max_context);
        if steps.is_empty() {
            return None;
        }
        let limits = steps.iter().map(|(size, _)| *size).chain([max_context]);
        let prices = std::iter::once((None, self.base.as_ref()))
            .chain(steps.iter().map(|(size, rates)| (Some(*size), *rates)));
        let choices = limits
            .zip(prices)
            .map(|(limit, (past, rates))| ModelOptionChoice {
                id: limit.to_string(),
                label: compact_tokens(limit),
                description: rates.map(|rates| price(rates, past)),
                patch: ModelRequestPatch::default(),
            })
            .collect();
        Some(ModelOptionDefinition {
            id: MAX_CONTEXT_OPTION_ID.into(),
            label: "Context window".into(),
            description: None,
            required: false,
            active_when: None,
            binding: None,
            kind: ModelOptionKind::Choice { choices },
        })
    }
}

fn price(rates: &TokenRates, past: Option<usize>) -> String {
    let past = past.map_or_else(String::new, |size| {
        format!(" past {}", compact_tokens(size))
    });
    format!(
        "{} in, {} out{past}",
        dollars(rates.input),
        dollars(rates.output)
    )
}

fn dollars(amount: Usd) -> String {
    let amount = amount.to_string();
    match amount.split_once('.') {
        Some((whole, "0000")) => whole.to_owned(),
        Some((whole, cents)) => format!("{whole}.{:0<2}", cents.trim_end_matches('0')),
        None => amount,
    }
}

fn rates(value: &Value) -> Option<TokenRates> {
    let rate = |key| match value.get(key) {
        None => Ok(None),
        Some(rate) => rate
            .as_f64()
            .and_then(Usd::from_dollars)
            .map(Some)
            .ok_or(()),
    };
    let [input, output, cache_read, cache_write, reasoning] =
        ["input", "output", "cache_read", "cache_write", "reasoning"].map(rate);
    Some(TokenRates {
        input: input.ok()??,
        output: output.ok()??,
        cache_read: cache_read.ok()?,
        cache_write: cache_write.ok()?,
        reasoning: reasoning.ok()?,
    })
}

pub(crate) fn parse_rates(cost: &CatalogCost, usage: &TokenUsage) -> Option<TokenRates> {
    let prompt = usage
        .input_tokens
        .saturating_add(usage.cache_read_tokens)
        .saturating_add(usage.cache_write_tokens) as u64;
    let mut selected = &cost.base;
    let mut selected_size = 0;
    for tier in &cost.tiers {
        if prompt > tier.size && tier.size >= selected_size {
            selected = &tier.rates;
            selected_size = tier.size;
        }
    }
    selected.clone()
}

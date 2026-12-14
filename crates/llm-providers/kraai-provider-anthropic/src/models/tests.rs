use super::*;
use serde_json::json;

fn listed() -> Vec<ModelInfo> {
    serde_json::from_value(json!([
        {
            "id": "claude-listed",
            "display_name": "Claude Listed",
            "max_input_tokens": 1_000_000,
            "max_tokens": 128_000,
            "capabilities": {
                "image_input": {"supported": true},
                "context_management": {"compact_20260112": {"supported": true}, "supported": true},
                "compaction": {"supported": true, "summarize": {"supported": false}},
                "effort": {
                    "supported": true,
                    "low": {"supported": true}, "medium": {"supported": true},
                    "high": {"supported": true}, "xhigh": {"supported": false},
                    "max": {"supported": true}
                }
            }
        },
        {"id": "proxied", "max_input_tokens": 0, "max_tokens": 0}
    ]))
    .unwrap()
}

fn levels(model: &Model) -> Vec<kraai_types::ModelOptionChoice> {
    model
        .options
        .iter()
        .find(|option| option.id == REASONING_EFFORT_OPTION_ID)
        .map(|option| match &option.kind {
            ModelOptionKind::Choice { choices } => choices.clone(),
            ModelOptionKind::Boolean { .. } | ModelOptionKind::Integer { .. } => Vec::new(),
        })
        .unwrap_or_default()
}

fn effort_choices(model: &Model) -> Vec<String> {
    levels(model).into_iter().map(|choice| choice.id).collect()
}

#[test]
fn listed_models_take_limits_images_and_effort_from_their_capabilities() {
    let listed = listed();
    let configs = BTreeMap::from([(
        ModelId::new("configured"),
        ConfiguredModelMetadata {
            max_output: Some(8_000),
            ..ConfiguredModelMetadata::default()
        },
    )]);
    let models = Resolver {
        configs: &configs,
        api: "https://api.anthropic.com/v1",
    }
    .resolve(&listed, None);
    let model = models.get(&ModelId::new("claude-listed")).unwrap();
    assert_eq!(model.name, "Claude Listed");
    assert_eq!(
        (model.max_context, model.max_output, model.supports_images),
        (Some(1_000_000), Some(128_000), true)
    );
    assert_eq!(
        effort_choices(model),
        ["off", "low", "medium", "high", "max"]
    );
    let proxied = models.get(&ModelId::new("proxied")).unwrap();
    assert_eq!((proxied.max_context, proxied.max_output), (None, None));
    let configured = models.get(&ModelId::new("configured")).unwrap();
    assert_eq!(configured.max_output, Some(8_000));
    assert_eq!(listed.first().unwrap().native_compaction(), Some(false));
    assert_eq!(listed.get(1).unwrap().native_compaction(), None);
}

#[test]
fn thinking_turns_off_only_the_way_the_listing_allows() {
    let types = |adaptive: bool, disabled: bool, between_tools: bool| {
        json!({"thinking": {"supported": true, "types": {
            "adaptive": {"supported": adaptive},
            "disabled": {"supported": disabled},
            "between_tools": {"supported": between_tools}
        }}})
    };
    let listed: Vec<ModelInfo> = serde_json::from_value(json!([
        {"id": "disables", "capabilities": types(true, true, false)},
        {"id": "between", "capabilities": types(true, false, true)},
        {"id": "always", "capabilities": types(true, false, false)},
        {"id": "budget-only", "capabilities": types(false, true, false)}
    ]))
    .unwrap();
    let models = Resolver {
        configs: &BTreeMap::new(),
        api: "https://api.anthropic.com/v1",
    }
    .resolve(&listed, None);
    let off = |id: &str| {
        levels(models.get(&ModelId::new(id)).unwrap())
            .into_iter()
            .find(|choice| choice.id == THINKING_OFF)
            .map(|choice| choice.patch.body)
    };
    assert_eq!(
        off("disables"),
        Some([("thinking".into(), json!({"type": "disabled"}))].into())
    );
    assert_eq!(
        off("between"),
        Some([("thinking".into(), json!({"type": "between_tools"}))].into())
    );
    assert_eq!(off("always"), None);
    assert_eq!(
        effort_choices(models.get(&ModelId::new("always")).unwrap()),
        ["low", "medium", "high"]
    );
    assert!(effort_choices(models.get(&ModelId::new("budget-only")).unwrap()).is_empty());
}

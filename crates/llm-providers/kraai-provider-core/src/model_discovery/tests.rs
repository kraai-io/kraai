use serde_json::json;

use super::*;

#[test]
fn concrete_efforts_come_from_metadata_and_omitted_default_markers_are_removed() {
    let metadata: DiscoveredModelOptions = serde_json::from_value(json!({
        "reasoning_options":[{"type":"effort","values":[null,"future-effort"]}]
    }))
    .unwrap();
    let definitions = metadata.definitions(ModelOptionsProtocol::OpenAiChatCompletions);
    let mut body = json!({});
    crate::apply_model_options(
        &definitions,
        &ModelOptionValues::from([(
            "reasoning_effort".into(),
            ModelOptionValue::Choice("future-effort".into()),
        )]),
        &mut body,
    )
    .unwrap();
    assert_eq!(body, json!({"reasoning_effort":"future-effort"}));
    assert!(
        crate::apply_model_options(&definitions, &ModelOptionValues::new(), &mut body).is_err()
    );
}

#[test]
fn native_reasoning_levels_preserve_explicit_option_descriptors() {
    let metadata: DiscoveredModelOptions = serde_json::from_value(json!({
        "options":[
            {"id":"reasoning_enabled","label":"Thinking","type":"boolean","required":true,
                "binding":{"type":"body","path":"/thinking/enabled"}},
            {"id":"custom_gate","label":"Custom reasoning","type":"boolean","required":true},
            {"id":"reasoning_effort","label":"Endpoint effort","type":"choice","required":true,
                "binding":{"type":"body","path":"/custom/effort"},
                "active_when":{"option":"custom_gate","value":true},
                "choices":[{"id":"endpoint-effort","label":"Endpoint effort"}]}
        ]
    }))
    .unwrap();
    let definitions = metadata.definitions_with_reasoning_levels(
        ModelOptionsProtocol::OpenAiChatCompletions,
        ["native-effort".into()],
    );
    assert_eq!(
        definitions
            .iter()
            .find(|option| option.id == "reasoning_effort"),
        metadata
            .options
            .iter()
            .find(|option| option.id == "reasoning_effort")
    );
    let mut body = json!({});
    crate::apply_model_options(
        &definitions,
        &ModelOptionValues::from([
            ("reasoning_enabled".into(), ModelOptionValue::Boolean(false)),
            ("custom_gate".into(), ModelOptionValue::Boolean(true)),
            (
                "reasoning_effort".into(),
                ModelOptionValue::Choice("endpoint-effort".into()),
            ),
        ]),
        &mut body,
    )
    .unwrap();
    assert_eq!(
        body,
        json!({"thinking":{"enabled":false},"custom":{"effort":"endpoint-effort"}})
    );
}

#[test]
fn explicit_descriptors_from_each_source_preserve_conditions_over_native_shorthand() {
    let catalog: DiscoveredModelOptions = serde_json::from_value(json!({
        "reasoning_options":[
            {"type":"toggle"},
            {"type":"effort","values":["catalog-effort"]},
            {"type":"budget_tokens","min":1024,"max":16384}
        ]
    }))
    .unwrap();
    let explicit: DiscoveredModelOptions = serde_json::from_value(json!({
        "options":[
            {"id":"custom_gate","label":"Custom gate","type":"boolean","required":true},
            {"id":"reasoning_effort","label":"Custom effort","type":"choice","required":true,
                "binding":{"type":"body","path":"/custom/effort"},
                "choices":[{"id":"custom-effort","label":"Custom effort"}]},
            {"id":"reasoning_budget","label":"Custom budget","type":"integer","required":true,
                "min":1,"max":10000,"binding":{"type":"body","path":"/custom/budget"},
                "active_when":{"option":"custom_gate","value":true}}
        ]
    }))
    .unwrap();
    for catalog_explicit in [false, true] {
        let mut catalog = catalog.clone();
        let mut native = DiscoveredModelOptions::default();
        if catalog_explicit {
            catalog.options.clone_from(&explicit.options);
        } else {
            native.options.clone_from(&explicit.options);
        }
        let definitions = native.definitions_with_fallback(
            ModelOptionsProtocol::OpenRouterChatCompletions,
            ["native-effort".into()],
            &catalog,
        );
        for expected in &explicit.options {
            assert_eq!(
                definitions.iter().find(|option| option.id == expected.id),
                Some(expected)
            );
        }
        let mut body = json!({});
        crate::apply_model_options(
            &definitions,
            &ModelOptionValues::from([
                ("reasoning_enabled".into(), ModelOptionValue::Boolean(false)),
                ("custom_gate".into(), ModelOptionValue::Boolean(true)),
                (
                    "reasoning_effort".into(),
                    ModelOptionValue::Choice("custom-effort".into()),
                ),
                ("reasoning_budget".into(), ModelOptionValue::Integer(4096)),
            ]),
            &mut body,
        )
        .unwrap();
        assert_eq!(
            body,
            json!({"reasoning":{"enabled":false},"custom":{"effort":"custom-effort","budget":4096}})
        );
    }
}

#[test]
fn independent_modes_are_optional_allow_explicit_off_and_compose_body_and_header_effects() {
    let metadata: DiscoveredModelOptions = serde_json::from_value(json!({
        "experimental":{"modes":{
            "fast":{"provider":{"body":{"speed":"fast"},"headers":{"x-speed":"fast"}}},
            "pro":{"provider":{"body":{"quality":"pro"}}}
        }}
    }))
    .unwrap();
    let definitions = metadata.definitions(ModelOptionsProtocol::OpenAiChatCompletions);
    assert!(kraai_types::validate_model_options(&definitions, &ModelOptionValues::new()).is_ok());
    let mut unset = json!({"model":"custom"});
    let headers =
        crate::apply_model_options(&definitions, &ModelOptionValues::new(), &mut unset).unwrap();
    assert_eq!(unset, json!({"model":"custom"}));
    assert!(headers.is_empty());
    for enabled in [false, true] {
        let mut body = json!({"model":"custom"});
        let headers = crate::apply_model_options(
            &definitions,
            &ModelOptionValues::from([
                ("mode:fast".into(), ModelOptionValue::Boolean(enabled)),
                ("mode:pro".into(), ModelOptionValue::Boolean(true)),
            ]),
            &mut body,
        )
        .unwrap();
        assert_eq!(body.get("speed"), enabled.then_some(&json!("fast")));
        assert_eq!(body.get("quality"), Some(&json!("pro")));
        assert_eq!(
            headers.get("x-speed").map(String::as_str),
            enabled.then_some("fast")
        );
    }
}

#[test]
fn modes_that_only_pick_a_service_tier_share_one_speed_option() {
    let metadata: DiscoveredModelOptions = serde_json::from_value(json!({
        "experimental":{"modes":{
            "fast":{"provider":{"body":{"service_tier":"priority"}}},
            "flex":{"provider":{"body":{"service_tier":"flex"}}},
            "priority":{"provider":{"body":{"service_tier":"priority"}}},
            "pro":{"provider":{"body":{"reasoning":{"mode":"pro"}}}}
        }}
    }))
    .unwrap();
    let definitions = metadata.definitions(ModelOptionsProtocol::OpenAiResponses);
    let speed = definitions
        .iter()
        .find(|option| option.id == kraai_types::SERVICE_TIER_OPTION_ID)
        .expect("missing speed option");
    let ModelOptionKind::Choice { choices } = &speed.kind else {
        panic!("speed is not a choice: {speed:?}");
    };
    assert!(
        choices
            .iter()
            .map(|choice| (choice.id.as_str(), choice.label.as_str()))
            .eq([("priority", "fast"), ("flex", "flex")])
    );
    assert!(definitions.iter().any(|option| option.id == "mode:pro"));
    assert!(definitions.iter().all(|option| option.id != "mode:fast"));
}

#[test]
fn unsupported_protocol_controls_are_not_exposed_and_the_toggle_becomes_an_off_level() {
    let metadata: DiscoveredModelOptions = serde_json::from_value(json!({
        "reasoning_options":[{"type":"toggle"},{"type":"budget_tokens","min":1024,"max":16384}]
    }))
    .unwrap();
    assert!(crate::model_options::only_optional_reasoning(
        &metadata.definitions(ModelOptionsProtocol::OpenAiChatCompletions),
        ModelOptionsProtocol::OpenAiChatCompletions
    ));
    let definitions = metadata.definitions(ModelOptionsProtocol::OpenRouterChatCompletions);
    assert!(
        definitions
            .iter()
            .all(|definition| definition.id != "reasoning_enabled" && !definition.required)
    );
    let body = |values: ModelOptionValues| {
        let mut body = json!({});
        crate::apply_model_options(&definitions, &values, &mut body).unwrap();
        body
    };
    let level = |id: &str| {
        (
            kraai_types::REASONING_EFFORT_OPTION_ID.to_string(),
            ModelOptionValue::Choice(id.into()),
        )
    };
    assert_eq!(body(ModelOptionValues::new()), json!({}));
    assert_eq!(
        body(ModelOptionValues::from([level(kraai_types::THINKING_OFF)])),
        json!({"reasoning":{"enabled":false}})
    );
    assert_eq!(
        body(ModelOptionValues::from([
            level("low"),
            ("reasoning_budget".into(), ModelOptionValue::Integer(4096)),
        ])),
        json!({"reasoning":{"enabled":true,"effort":"low","max_tokens":4096}})
    );
    let deepseek = metadata.definitions(ModelOptionsProtocol::DeepSeekChatCompletions);
    let mut off = json!({});
    crate::apply_model_options(
        &deepseek,
        &ModelOptionValues::from([level(kraai_types::THINKING_OFF)]),
        &mut off,
    )
    .unwrap();
    assert_eq!(off, json!({"thinking":{"type":"disabled"}}));
}

#[test]
fn the_toggle_stays_separate_when_another_option_depends_on_it() {
    let metadata: DiscoveredModelOptions = serde_json::from_value(json!({
        "reasoning_options":[{"type":"toggle"}],
        "options":[{"id":"reasoning_budget","label":"Budget","type":"integer","required":false,
            "binding":{"type":"body","path":"/reasoning/max_tokens"},
            "active_when":{"option":"reasoning_enabled","value":true}}]
    }))
    .unwrap();
    let definitions = metadata.definitions(ModelOptionsProtocol::OpenRouterChatCompletions);
    kraai_types::validate_model_option_values(&definitions, &ModelOptionValues::new(), false)
        .unwrap();
    let effort = definitions
        .iter()
        .find(|definition| definition.id == kraai_types::REASONING_EFFORT_OPTION_ID)
        .unwrap();
    assert_eq!(
        effort
            .active_when
            .as_ref()
            .map(|condition| &condition.option),
        Some(&kraai_types::REASONING_TOGGLE_OPTION_ID.to_string())
    );
}

#[test]
fn models_without_reasoning_metadata_still_send_explicit_reasoning_settings() {
    let definitions =
        DiscoveredModelOptions::default().definitions(ModelOptionsProtocol::OpenAiChatCompletions);
    let mut body = json!({});
    crate::apply_model_options(&definitions, &ModelOptionValues::new(), &mut body).unwrap();
    assert_eq!(body, json!({}));
    let values = kraai_types::parse_model_option_assignments(
        &definitions,
        &["reasoning_effort=xhigh".into()],
        ModelOptionValues::new(),
    )
    .unwrap();
    crate::apply_model_options(&definitions, &values, &mut body).unwrap();
    assert_eq!(body, json!({"reasoning_effort":"xhigh"}));
    let router = DiscoveredModelOptions::default()
        .definitions(ModelOptionsProtocol::OpenRouterChatCompletions);
    let mut body = json!({});
    crate::apply_model_options(
        &router,
        &ModelOptionValues::from([
            (
                "reasoning_effort".into(),
                ModelOptionValue::Choice("high".into()),
            ),
            ("reasoning_budget".into(), ModelOptionValue::Integer(2048)),
        ]),
        &mut body,
    )
    .unwrap();
    assert_eq!(
        body,
        json!({"reasoning":{"enabled":true,"effort":"high","max_tokens":2048}})
    );
}

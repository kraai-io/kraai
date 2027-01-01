use super::*;
use kraai_types::ModelOptionChoice;
use serde_json::json;

#[test]
fn effort_encoding_preserves_arbitrary_values_across_apis() {
    for (protocol, path) in [
        (ModelOptionsProtocol::OpenAiResponses, "/reasoning/effort"),
        (
            ModelOptionsProtocol::OpenAiChatCompletions,
            "/reasoning_effort",
        ),
        (
            ModelOptionsProtocol::AnthropicMessages,
            "/output_config/effort",
        ),
        (
            ModelOptionsProtocol::OpenRouterChatCompletions,
            "/reasoning/effort",
        ),
    ] {
        let definition = reasoning_effort_option(protocol, ["future-level".into()]);
        let values = ModelOptionValues::from([(
            "reasoning_effort".into(),
            ModelOptionValue::Choice("future-level".into()),
        )]);
        let mut body = json!({"model": "test", "reasoning": {"context": "all_turns"}});
        let headers = apply_model_options(&[definition], &values, &mut body).unwrap();
        assert!(body.pointer(path) == Some(&json!("future-level")));
        assert!(body.pointer("/reasoning/context") == Some(&json!("all_turns")));
        assert!(headers.is_empty());
    }
}

#[test]
fn a_speed_is_sent_only_when_chosen() {
    assert!(service_tier_option(Vec::new()).is_none());
    let definitions = Vec::from_iter(service_tier_option(vec![ModelOptionChoice {
        id: "advertised-tier".into(),
        label: "Advertised speed".into(),
        description: None,
        patch: ModelRequestPatch::default(),
    }]));
    let mut body = json!({"model":"custom"});
    apply_model_options(&definitions, &ModelOptionValues::new(), &mut body).unwrap();
    assert_eq!(body, json!({"model":"custom"}));
    let selected = ModelOptionValues::from([(
        "service_tier".into(),
        ModelOptionValue::Choice("advertised-tier".into()),
    )]);
    apply_model_options(&definitions, &selected, &mut body).unwrap();
    assert_eq!(body.get("service_tier"), Some(&json!("advertised-tier")));
}

#[test]
fn supplied_mode_patches_compose_with_reasoning_and_headers() {
    let reasoning = reasoning_effort_option(ModelOptionsProtocol::OpenAiResponses, ["deep".into()]);
    let mode = ModelOptionDefinition {
        id: "custom_speed".into(),
        label: "Speed".into(),
        description: None,
        required: true,
        active_when: None,
        binding: None,
        kind: ModelOptionKind::Choice {
            choices: vec![ModelOptionChoice {
                id: "quick".into(),
                label: "Quick".into(),
                description: None,
                patch: ModelRequestPatch {
                    body: BTreeMap::from([
                        ("service_tier".into(), json!("priority")),
                        ("reasoning".into(), json!({"mode": "pro"})),
                    ]),
                    headers: BTreeMap::from([("X-Feature".into(), "preview".into())]),
                },
            }],
        },
    };
    let values = ModelOptionValues::from([
        (
            "reasoning_effort".into(),
            ModelOptionValue::Choice("deep".into()),
        ),
        (
            "custom_speed".into(),
            ModelOptionValue::Choice("quick".into()),
        ),
    ]);
    let mut body = json!({"model":"custom"});
    let headers = apply_model_options(&[reasoning, mode], &values, &mut body).unwrap();
    assert!(
        body == json!({"model":"custom", "service_tier":"priority", "reasoning":{"effort":"deep", "mode":"pro"}})
    );
    assert!(headers.get("x-feature").map(String::as_str) == Some("preview"));
}

#[test]
fn conflicting_settings_fail_without_modifying_the_request() {
    let definition =
        reasoning_effort_option(ModelOptionsProtocol::OpenAiResponses, ["deep".into()]);
    let mut conflict = definition.clone();
    conflict.id = "other".into();
    let values = ModelOptionValues::from([
        (
            "reasoning_effort".into(),
            ModelOptionValue::Choice("deep".into()),
        ),
        ("other".into(), ModelOptionValue::Choice("shallow".into())),
    ]);
    conflict.kind = ModelOptionKind::Choice {
        choices: vec![ModelOptionChoice {
            id: "shallow".into(),
            label: "Shallow".into(),
            description: None,
            patch: Default::default(),
        }],
    };
    let original = json!({"model":"custom", "reasoning":{"context":"all_turns"}});
    let mut body = original.clone();
    let definitions = vec![definition, conflict];
    assert!(validate_model_option_effects(&definitions, &values).is_err());
    assert!(apply_model_options(&definitions, &values, &mut body).is_err());
    assert!(body == original);
}

#[test]
fn integer_bindings_handle_custom_keys_and_existing_arrays() {
    let definition = ModelOptionDefinition {
        id: "custom".into(),
        label: "Custom".into(),
        description: None,
        required: true,
        active_when: None,
        binding: Some(ModelOptionBinding::Body {
            path: "/extensions/0/a~1b~0c".into(),
        }),
        kind: ModelOptionKind::Integer {
            min: Some(1),
            max: Some(10),
        },
    };
    let values = ModelOptionValues::from([("custom".into(), ModelOptionValue::Integer(7))]);
    let mut body = json!({"extensions":[{}]});
    apply_model_options(std::slice::from_ref(&definition), &values, &mut body).unwrap();
    assert!(body == json!({"extensions":[{"a/b~c":7}]}));
    for index in ["00", "+0"] {
        let mut alias = definition.clone();
        alias.id = "alias".into();
        alias.binding = Some(ModelOptionBinding::Body {
            path: format!("/extensions/{index}/a~1b~0c"),
        });
        let mut selected = values.clone();
        selected.insert("alias".into(), ModelOptionValue::Integer(8));
        let original = body.clone();
        let definitions = vec![definition.clone(), alias];
        assert!(apply_model_options(&definitions, &selected, &mut body).is_err());
        assert!(body == original);
    }
}

#[test]
fn unsupported_api_controls_are_not_invented() {
    assert!(reasoning_toggle_option(ModelOptionsProtocol::OpenAiResponses).is_none());
    assert!(
        reasoning_budget_option(ModelOptionsProtocol::OpenAiChatCompletions, Some(1), None)
            .is_none()
    );
}

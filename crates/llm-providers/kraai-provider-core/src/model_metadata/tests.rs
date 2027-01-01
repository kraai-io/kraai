use super::*;

#[test]
fn explicit_settings_override_catalog_capabilities() {
    let catalog = crate::CatalogModelMetadata {
        name: Some("Catalog".into()),
        max_context: Some(65536),
        max_output: Some(32768),
        supports_images: Some(true),
        supports_tools: None,
        model_type: None,
        options: Vec::new(),
        cost: None,
    };
    let id = kraai_types::ModelId::new("model");
    let discovered = ConfiguredModelMetadata::default().resolve(id.clone(), Some(catalog.clone()));
    assert!(discovered.supports_images);
    assert_eq!(discovered.max_context, Some(65536));
    assert_eq!(discovered.max_output, Some(32768));
    let configured = ConfiguredModelMetadata {
        name: Some("Override".into()),
        max_context: Some(4096),
        max_output: Some(2048),
        supports_images: Some(false),
        native_compaction: None,
        options: Vec::new(),
        remove_options: Vec::new(),
    }
    .resolve(id, Some(catalog));
    assert!(!configured.supports_images);
    assert_eq!(configured.max_context, Some(4096));
    assert_eq!(configured.max_output, Some(2048));
    assert_eq!(configured.name, "Override");
}

#[test]
fn validation_keeps_field_order_and_typed_errors() {
    let config = DynamicConfig::from([
        (String::from("name"), DynamicValue::Bool(false)),
        (
            String::from("max_context"),
            DynamicValue::String(String::from("100")),
        ),
    ]);
    assert_eq!(
        ConfiguredModelMetadata::validate(&config),
        vec![
            ValidationError {
                field: String::from("name"),
                message: String::from("Display Name must be a string"),
            },
            ValidationError {
                field: String::from("max_context"),
                message: String::from("Max Context must be an integer"),
            },
        ],
    );
    for (field, label) in [("max_context", "Max Context"), ("max_output", "Max Output")] {
        for tokens in [-1, 0] {
            assert_eq!(
                ConfiguredModelMetadata::validate(&DynamicConfig::from([(
                    String::from(field),
                    DynamicValue::Integer(tokens),
                )])),
                vec![ValidationError {
                    field: String::from(field),
                    message: format!("{label} must be greater than zero"),
                }],
            );
        }
    }
}

#[test]
fn parsing_keeps_existing_permissive_values_and_name_whitespace() {
    for (name, expected) in [
        (
            DynamicValue::String(String::from("  Model 🦀  ")),
            Some("  Model 🦀  "),
        ),
        (DynamicValue::String(String::from(" \t\n")), None),
        (DynamicValue::Bool(false), None),
    ] {
        let metadata = ConfiguredModelMetadata::from_config(&DynamicConfig::from([
            (String::from("name"), name),
            (String::from("max_context"), DynamicValue::Integer(0)),
        ]))
        .unwrap();
        assert_eq!(metadata.name.as_deref(), expected);
        assert_eq!(metadata.max_context, Some(0));
    }
    let metadata = ConfiguredModelMetadata::from_config(&DynamicConfig::from([(
        String::from("max_context"),
        DynamicValue::Bool(false),
    )]))
    .unwrap();
    assert_eq!(metadata.max_context, None);
    assert!(
        ConfiguredModelMetadata::from_config(&DynamicConfig::from([(
            String::from("max_context"),
            DynamicValue::Integer(-1),
        )]))
        .is_err()
    );
}

#[test]
fn configured_option_conditions_can_reference_inherited_definitions() {
    let toggle =
        crate::reasoning_toggle_option(crate::ModelOptionsProtocol::OpenRouterChatCompletions)
            .expect("missing toggle");
    let mut budget = crate::reasoning_budget_option(
        crate::ModelOptionsProtocol::OpenRouterChatCompletions,
        Some(1),
        Some(10000),
    )
    .expect("missing budget");
    budget.active_when = Some(kraai_types::ModelOptionCondition {
        option: toggle.id.clone(),
        value: kraai_types::ModelOptionValue::Boolean(true),
    });
    let id = kraai_types::ModelId::new("model");
    let config = crate::ModelConfig {
        id: id.clone(),
        provider_id: kraai_types::ProviderId::new("provider"),
        options: vec![budget],
        remove_options: Vec::new(),
        config: DynamicConfig::new(),
    };
    let metadata = ConfiguredModelMetadata::from_model_config(&config).unwrap();
    let model = metadata.resolve(
        id,
        Some(crate::CatalogModelMetadata {
            options: vec![toggle],
            ..Default::default()
        }),
    );
    assert!(
        kraai_types::validate_model_option_values(&model.options, &Default::default(), false)
            .is_ok()
    );
}

#[test]
fn duplicate_override_and_removal_ids_fail_before_merging() {
    let option = crate::reasoning_effort_option(
        crate::ModelOptionsProtocol::OpenAiChatCompletions,
        ["custom".into()],
    );
    let mut config = crate::ModelConfig {
        id: kraai_types::ModelId::new("model"),
        provider_id: kraai_types::ProviderId::new("provider"),
        options: vec![option.clone(), option],
        remove_options: Vec::new(),
        config: DynamicConfig::new(),
    };
    assert!(ConfiguredModelMetadata::from_model_config(&config).is_err());
    config.options.clear();
    config.remove_options = vec!["mode".into(), "mode".into()];
    assert!(ConfiguredModelMetadata::from_model_config(&config).is_err());
    config.remove_options = vec!["".into()];
    assert!(ConfiguredModelMetadata::from_model_config(&config).is_err());
}

#[test]
fn price_steps_become_context_choices_unless_the_limit_is_configured() {
    let cost = crate::CatalogCost::from_models_dev(&serde_json::json!({
        "input": 2, "output": 10,
        "tiers": [
            {"tier": {"type": "context", "size": 2_000_000}, "input": 9, "output": 9},
            {"tier": {"type": "context", "size": 272_000}, "input": 4, "output": 15.5}
        ]
    }));
    let catalog = crate::CatalogModelMetadata {
        max_context: Some(1_050_000),
        cost,
        ..Default::default()
    };
    let id = kraai_types::ModelId::new("model");
    let model = ConfiguredModelMetadata::default().resolve(id.clone(), Some(catalog.clone()));
    let Some(kraai_types::ModelOptionKind::Choice { choices }) =
        model.options.first().map(|option| &option.kind)
    else {
        panic!("missing context choices: {:?}", model.options);
    };
    assert!(
        choices
            .iter()
            .map(|choice| (
                choice.id.as_str(),
                choice.label.as_str(),
                choice.description.as_deref()
            ))
            .eq([
                ("272000", "272k", Some("$2 in, $10 out")),
                ("1050000", "1.05M", Some("$4 in, $15.50 out past 272k")),
            ])
    );
    assert_eq!(model.context_limit(&Default::default()), Some(272_000));
    let configured = ConfiguredModelMetadata {
        max_context: Some(600_000),
        ..Default::default()
    }
    .resolve(id, Some(catalog));
    assert!(configured.options.is_empty());
    assert_eq!(
        configured.price.as_deref(),
        Some("$4 in, $15.50 out past 272k")
    );
    assert_eq!(configured.context_limit(&Default::default()), Some(600_000));
}

#[test]
fn a_model_without_price_steps_keeps_its_price() {
    let price = |cost| {
        let catalog = crate::CatalogModelMetadata {
            cost: crate::CatalogCost::from_models_dev(&cost),
            ..Default::default()
        };
        ConfiguredModelMetadata::default()
            .resolve(kraai_types::ModelId::new("model"), Some(catalog))
            .price
    };
    assert_eq!(
        price(serde_json::json!({"input": 0.25, "output": 1.5})).as_deref(),
        Some("$0.25 in, $1.50 out")
    );
    assert_eq!(price(serde_json::json!({})), None);
}

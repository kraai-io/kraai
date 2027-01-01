use super::*;
use kraai_types::ModelId;
use serde_json::json;

#[tokio::test]
async fn proxy_models_resolve_canonical_metadata_and_rates() {
    let catalog = catalog_from(serde_json::json!({
        "fetched_at": 123,
        "providers": {
            "openai": {"models": {"gpt-6.1-sol": {
                "canonical_model_id": "openai/gpt-6.1-sol",
                "limit": {"context": 400000}, "modalities": {"input": ["text", "image"]},
                "cost": {"input": 2, "output": 8}
            }}},
            "anthropic": {"models": {"claude": {
                "canonical_model_id": "anthropic/claude",
                "limit": {"context": 200000}, "cost": {"input": 3, "output": 15}
            }}},
            "reseller": {"api": "https://reseller.test/v1", "models": {
                "gpt-6.1-sol": {"canonical_model_id": "openai/gpt-6.1-sol",
                    "limit": {"context": 1000}, "cost": {"input": 99, "output": 99}},
                "claude": {"canonical_model_id": "anthropic/claude"}
            }}
        }
    }))
    .await;
    for (model, context, source, input) in [
        ("gpt-6.1-sol", 400000, "openai/gpt-6.1-sol", 2),
        ("openai/gpt-6.1-sol", 400000, "openai/gpt-6.1-sol", 2),
        ("claude", 200000, "anthropic/claude", 3),
    ] {
        assert_eq!(
            catalog
                .metadata(None, Some("http://localhost:8080/v1"), model)
                .await
                .and_then(|metadata| metadata.max_context),
            Some(context)
        );
        let result = catalog
            .lookup(
                None,
                Some("http://localhost:8080/v1"),
                model,
                CatalogPricingSource::Manufacturer,
            )
            .await;
        assert!(result.is_some_and(|(cost, actual_source, timestamp)| {
            base_input(&cost) == Usd::from_dollars(f64::from(input))
                && actual_source == format!("models.dev/{source}")
                && timestamp == 123
        }));
    }
    for (provider, api) in [
        (Some("reseller"), Some("http://localhost:8080/v1")),
        (None, Some("https://reseller.test/v1")),
    ] {
        assert_eq!(
            catalog
                .metadata(provider, api, "gpt-6.1-sol")
                .await
                .and_then(|metadata| metadata.max_context),
            Some(1000)
        );
        assert!(
            catalog
                .lookup(provider, api, "gpt-6.1-sol", CatalogPricingSource::Provider)
                .await
                .is_some_and(
                    |(cost, source, _)| base_input(&cost) == Usd::from_dollars(99.0)
                        && source == "models.dev/reseller/gpt-6.1-sol"
                )
        );
        assert!(
            catalog
                .metadata(provider, api, "openai/gpt-6.1-sol")
                .await
                .is_none()
        );
        assert!(
            catalog
                .lookup(
                    provider,
                    api,
                    "openai/gpt-6.1-sol",
                    CatalogPricingSource::Manufacturer
                )
                .await
                .is_none()
        );
    }
}

#[tokio::test]
async fn inference_rejects_conflicting_or_unresolved_canonical_models() {
    let catalog = catalog_from(serde_json::json!({
        "fetched_at": 123,
        "providers": {
            "one": {"api": "https://shared.test/v1", "models": {
                "conflict": {"canonical_model_id": "one/conflict"},
                "unresolved": {"canonical_model_id": "missing/model"},
                "indirect": {"canonical_model_id": "two/alias"},
                "unique": {},
                "mixed": {"canonical_model_id": "one/mixed"}
            }},
            "two": {"api": "https://shared.test/v1", "models": {
                "conflict": {"canonical_model_id": "two/conflict"},
                "alias": {"canonical_model_id": "one/unique"},
                "mixed": {}
            }}
        }
    }))
    .await;
    for model in ["conflict", "unresolved", "indirect", "mixed", "unknown"] {
        assert!(
            resolve(&catalog, None, Some("https://proxy.test/v1"), model)
                .await
                .is_none()
        );
    }
    assert!(resolve(&catalog, None, None, "unique").await.is_some());
    assert!(
        resolve(&catalog, None, Some("https://shared.test/v1"), "unique")
            .await
            .is_none()
    );
    assert!(
        resolve(&catalog, Some("missing"), None, "unique")
            .await
            .is_none()
    );
    assert!(
        resolve(&catalog, Some("two"), None, "unique")
            .await
            .is_none()
    );
    assert!(
        resolve(
            &catalog,
            None,
            Some("https://api.groq.com/openai/v1"),
            "unique"
        )
        .await
        .is_none()
    );
}

#[tokio::test]
async fn stale_catalogs_keep_their_data_but_require_a_refresh() {
    let catalog = catalog_from(serde_json::json!({
        "fetched_at": 100,
        "providers": {"provider": {"models": {"model": {"cost": {"input": 2, "output": 3}}}}}
    }))
    .await;
    assert!(
        resolve(&catalog, Some("provider"), None, "model")
            .await
            .is_some()
    );
    assert!(is_fresh(100, 101));
    assert!(!is_fresh(100, 100 + MAX_AGE));
    assert!(!is_fresh(100, 99));
}

#[tokio::test]
async fn native_effort_overrides_catalog_values_and_the_toggle_becomes_an_off_level() {
    let catalog = catalog_from(serde_json::json!({
        "fetched_at":123,"providers":{
            "router":{"api":"https://router.test/v1","models":{"model":{
                "reasoning_options":[
                    {"type":"toggle"},
                    {"type":"effort","values":["catalog-effort"]},
                    {"type":"budget_tokens","min":1024,"max":16384}
                ]
            }}}
        }
    }))
    .await;
    let (mut metadata, catalog_options) = catalog
        .metadata_with_discovery(None, Some("https://router.test/v1"), "model", None)
        .await
        .expect("missing catalog model");
    metadata.options = crate::DiscoveredModelOptions::default().definitions_with_fallback(
        crate::ModelOptionsProtocol::OpenRouterChatCompletions,
        ["native-effort".into()],
        &catalog_options,
    );
    let model = crate::ConfiguredModelMetadata::default()
        .resolve(kraai_types::ModelId::new("model"), Some(metadata));
    assert!(kraai_types::validate_model_options(&model.options, &Default::default()).is_ok());
    let effort = model
        .options
        .iter()
        .find(|option| option.id == "reasoning_effort")
        .expect("missing effort");
    assert!(matches!(
        &effort.kind,
        kraai_types::ModelOptionKind::Choice { choices }
            if choices.iter().map(|choice| choice.id.as_str()).eq(["off", "native-effort"])
    ));
    let body = |level: &str| {
        let mut body = serde_json::json!({});
        crate::apply_model_options(
            &model.options,
            &kraai_types::ModelOptionValues::from([
                (
                    "reasoning_effort".into(),
                    kraai_types::ModelOptionValue::Choice(level.into()),
                ),
                (
                    "reasoning_budget".into(),
                    kraai_types::ModelOptionValue::Integer(4096),
                ),
            ]),
            &mut body,
        )
        .unwrap();
        body
    };
    assert_eq!(
        body("off"),
        serde_json::json!({"reasoning":{"enabled":false,"max_tokens":4096}})
    );
    assert_eq!(
        body("native-effort"),
        serde_json::json!({"reasoning":{"enabled":true,"effort":"native-effort","max_tokens":4096}})
    );
}

#[tokio::test]
async fn reasoning_options_and_modes_follow_the_serving_provider_without_manufacturer_fallback() {
    let catalog = catalog_from(serde_json::json!({
        "fetched_at": 123,
        "providers": {
            "manufacturer":{"models":{"model":{
                "canonical_model_id":"manufacturer/model",
                "name":"Canonical","limit":{"context":400000},
                "reasoning_options":[{"type":"effort","values":["manufacturer-effort"]}],
                "experimental":{"modes":{"manufacturer-mode":{"provider":{"body":{"speed":"manufacturer"}}}}}
            }}},
            "reseller":{"api":"https://reseller.test/v1","models":{"model":{
                "canonical_model_id":"manufacturer/model","name":"Reseller",
                "reasoning_options":[{"type":"effort","values":[null,"host-effort"]}],
                "experimental":{"modes":{"host-mode":{"provider":{"body":{"speed":"host"},"headers":{"x-mode":"host"}}}}}
            }}}
        }
    }))
    .await;
    let unknown = catalog
        .metadata_for_protocol(
            None,
            Some("https://unknown.test/v1"),
            "manufacturer/model",
            crate::ModelOptionsProtocol::OpenAiChatCompletions,
        )
        .await
        .expect("missing canonical metadata");
    assert_eq!(unknown.name.as_deref(), Some("Canonical"));
    assert!(crate::model_options::only_optional_reasoning(
        &unknown.options,
        crate::ModelOptionsProtocol::OpenAiChatCompletions
    ));
    let host = catalog
        .metadata_for_protocol(
            None,
            Some("https://reseller.test/v1"),
            "model",
            crate::ModelOptionsProtocol::OpenAiChatCompletions,
        )
        .await
        .expect("missing host metadata");
    let mut body = serde_json::json!({});
    let headers = crate::apply_model_options(
        &host.options,
        &kraai_types::ModelOptionValues::from([
            (
                "reasoning_effort".into(),
                kraai_types::ModelOptionValue::Choice("host-effort".into()),
            ),
            (
                "mode:host-mode".into(),
                kraai_types::ModelOptionValue::Boolean(true),
            ),
        ]),
        &mut body,
    )
    .unwrap();
    assert_eq!(
        body,
        serde_json::json!({"reasoning_effort":"host-effort","speed":"host"})
    );
    assert_eq!(headers.get("x-mode").map(String::as_str), Some("host"));
    let (_, discovery) = catalog
        .metadata_with_discovery(None, Some("https://reseller.test/v1"), "model", None)
        .await
        .expect("missing stored host options");
    let stored = serde_json::to_value(discovery).unwrap();
    assert_eq!(
        stored.pointer("/reasoning_options/0/values"),
        Some(&serde_json::json!([null, "host-effort"]))
    );
    assert_eq!(
        stored.pointer("/experimental/modes/host-mode/provider/body/speed"),
        Some(&serde_json::json!("host"))
    );
}

fn base_input(cost: &CatalogCost) -> Option<Usd> {
    cost.base.as_ref().map(|rates| rates.input)
}

#[tokio::test]
async fn catalog_price_steps_reach_the_resolved_model() {
    let catalog = catalog_from(json!({"fetched_at": 123, "providers": {"openai": {"models": {
        "stepped": {"limit": {"context": 1_050_000}, "cost": {"input": 2, "output": 10,
            "tiers": [{"tier": {"type": "context", "size": 272_000}, "input": 4, "output": 15}]}},
        "flat": {"limit": {"context": 1_050_000}, "cost": {"input": 2, "output": 10}}
    }}}}))
    .await;
    for (id, limit) in [("stepped", 272_000), ("flat", 1_050_000)] {
        let metadata = catalog.metadata(Some("openai"), None, id).await;
        let model = crate::ConfiguredModelMetadata::default().resolve(ModelId::new(id), metadata);
        assert_eq!(model.max_context, Some(1_050_000));
        assert_eq!(model.context_limit(&Default::default()), Some(limit));
    }
}

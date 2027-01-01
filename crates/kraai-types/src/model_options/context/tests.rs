use super::*;

fn definitions() -> Vec<ModelOptionDefinition> {
    serde_json::from_value(serde_json::json!([{
        "id": "max_context", "label": "Context window", "type": "choice",
        "choices": [{"id": "272000", "label": "272k"}, {"id": "1050000", "label": "1.05M"}]
    }]))
    .unwrap()
}

#[test]
fn an_unset_limit_is_the_first_choice_and_a_chosen_one_replaces_it() {
    let limit = |values: &ModelOptionValues| context_limit(&definitions(), values, Some(1_050_000));
    assert_eq!(limit(&ModelOptionValues::new()), Some(272_000));
    let chosen = ModelOptionValues::from([(
        MAX_CONTEXT_OPTION_ID.into(),
        ModelOptionValue::Choice("1050000".into()),
    )]);
    assert_eq!(limit(&chosen), Some(1_050_000));
    assert_eq!(context_limit(&[], &chosen, Some(200_000)), Some(200_000));
    assert_eq!(context_limit(&[], &chosen, None), None);
}

#[test]
fn token_amounts_are_shortened() {
    for (tokens, label) in [
        (900, "900"),
        (200_000, "200k"),
        (999_999, "999k"),
        (1_000_000, "1M"),
        (1_048_576, "1.05M"),
        (1_050_000, "1.05M"),
        (2_500_000, "2.5M"),
        (10_000_000, "10M"),
    ] {
        assert_eq!(compact_tokens(tokens), label);
    }
}

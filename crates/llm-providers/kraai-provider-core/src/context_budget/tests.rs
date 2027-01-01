use super::*;
use kraai_types::ConversationItem;

fn model(max_context: Option<usize>, max_output: Option<usize>) -> crate::Model {
    crate::Model {
        id: kraai_types::ModelId::new("model"),
        name: String::from("model"),
        max_context,
        price: None,
        max_output,
        supports_images: false,
        options: Vec::new(),
    }
}

fn user(text: &str) -> ConversationItem {
    ConversationItem::User {
        content: text.into(),
    }
}

fn request(messages: Vec<ConversationItem>, measured: Option<MeasuredInput>) -> ProviderRequest {
    ProviderRequest {
        messages: messages.into_iter().map(Into::into).collect(),
        script_tool: None,
        options: Default::default(),
        measured,
    }
}

fn sized(tokens: usize) -> ProviderRequest {
    request(Vec::new(), Some(MeasuredInput { items: 0, tokens }))
}

#[test]
fn input_is_the_measured_prefix_plus_an_estimate_of_the_rest() {
    let messages = vec![user("first"), user("second"), user("third")];
    let estimate = |items: &[ConversationItem]| -> usize {
        items.iter().map(ConversationItem::estimated_tokens).sum()
    };
    assert_eq!(
        request(messages.clone(), None).input_tokens(),
        estimate(&messages)
    );
    assert_eq!(
        request(
            messages.clone(),
            Some(MeasuredInput {
                items: 2,
                tokens: 1_000
            })
        )
        .input_tokens(),
        1_000 + estimate(&messages[2..])
    );
    assert_eq!(
        request(
            messages.clone(),
            Some(MeasuredInput {
                items: 4,
                tokens: 1_000
            })
        )
        .input_tokens(),
        estimate(&messages)
    );
}

#[test]
fn compaction_reserves_room_for_an_overrunning_response_and_the_summary() {
    assert_eq!(
        model(Some(200_000), Some(128_000)).compaction_point(&Default::default()),
        Some(160_000)
    );
    assert_eq!(
        model(Some(200_000), Some(8_192)).compaction_point(&Default::default()),
        Some(183_616)
    );
    assert_eq!(
        model(Some(200_000), None).compaction_point(&Default::default()),
        Some(160_000)
    );
    assert_eq!(
        model(Some(0), Some(8_192)).compaction_point(&Default::default()),
        None
    );
    assert_eq!(
        model(None, Some(8_192)).compaction_point(&Default::default()),
        None
    );
}

#[test]
fn responses_may_use_the_rest_of_the_window() {
    assert_eq!(
        model(Some(16_000), None).output_limit(&sized(5_000)),
        Some(11_000)
    );
    assert_eq!(
        model(Some(16_000), None).output_limit(&sized(15_900)),
        Some(100)
    );
    assert_eq!(
        model(Some(16_000), Some(4_096)).output_limit(&sized(5_000)),
        Some(4_096)
    );
    assert_eq!(
        model(None, Some(4_096)).output_limit(&sized(5_000)),
        Some(4_096)
    );
    assert_eq!(model(None, None).output_limit(&sized(5_000)), None);
    assert_eq!(
        model(Some(16_000), Some(8_192)).output_limit(&sized(16_000)),
        None
    );
}

#[test]
fn only_a_limit_set_by_the_context_left_counts_as_context_bound() {
    assert!(model(Some(16_000), None).output_limited_by_context(&sized(5_000)));
    assert!(model(Some(16_000), Some(8_192)).output_limited_by_context(&sized(10_000)));
    assert!(!model(Some(16_000), Some(4_096)).output_limited_by_context(&sized(5_000)));
    assert!(!model(None, Some(4_096)).output_limited_by_context(&sized(5_000)));
    assert!(!model(None, None).output_limited_by_context(&sized(5_000)));
}

#[test]
fn the_chosen_context_sets_the_compaction_point_and_the_room_for_output() {
    let mut model = model(Some(1_050_000), Some(128_000));
    model.options = serde_json::from_value(serde_json::json!([{
        "id": "max_context", "label": "Context window", "type": "choice",
        "choices": [{"id": "272000", "label": "272k"}, {"id": "1050000", "label": "1.05M"}]
    }]))
    .unwrap();
    let mut request = sized(200_000);
    assert_eq!(model.compaction_point(&request.options), Some(217_600));
    assert_eq!(model.output_limit(&request), Some(72_000));
    assert!(model.output_limited_by_context(&request));
    model.use_full_context(&mut request.options);
    assert_eq!(model.compaction_point(&request.options), Some(840_000));
    assert_eq!(model.output_limit(&request), Some(128_000));
}

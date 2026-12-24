use super::*;
use kraai_types::ConversationItem;

fn model(max_context: Option<usize>, max_output: Option<usize>) -> crate::Model {
    crate::Model {
        id: kraai_types::ModelId::new("model"),
        name: String::from("model"),
        max_context,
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
        model(Some(200_000), Some(128_000)).compaction_point(),
        Some(160_000)
    );
    assert_eq!(
        model(Some(200_000), Some(8_192)).compaction_point(),
        Some(183_616)
    );
    assert_eq!(model(Some(200_000), None).compaction_point(), Some(160_000));
    assert_eq!(model(Some(0), Some(8_192)).compaction_point(), None);
    assert_eq!(model(None, Some(8_192)).compaction_point(), None);
}

#[test]
fn responses_may_use_the_rest_of_the_window() {
    assert_eq!(model(Some(16_000), None).output_limit(5_000), Some(11_000));
    assert_eq!(model(Some(16_000), None).output_limit(15_900), Some(100));
    assert_eq!(
        model(Some(16_000), Some(4_096)).output_limit(5_000),
        Some(4_096)
    );
    assert_eq!(model(None, Some(4_096)).output_limit(5_000), Some(4_096));
    assert_eq!(model(None, None).output_limit(5_000), None);
    assert_eq!(model(Some(16_000), Some(8_192)).output_limit(16_000), None);
}

#[test]
fn only_a_limit_set_by_the_context_left_counts_as_context_bound() {
    assert!(model(Some(16_000), None).output_limited_by_context(5_000));
    assert!(model(Some(16_000), Some(8_192)).output_limited_by_context(10_000));
    assert!(!model(Some(16_000), Some(4_096)).output_limited_by_context(5_000));
    assert!(!model(None, Some(4_096)).output_limited_by_context(5_000));
    assert!(!model(None, None).output_limited_by_context(5_000));
}

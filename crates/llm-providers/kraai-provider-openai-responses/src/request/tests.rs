use super::*;
use serde_json::json;

#[test]
fn only_reasoning_with_encrypted_content_is_opaque() {
    assert!(
        opaque_reasoning(&json!({"type":"reasoning","id":"rs_1","encrypted_content":"gAAA"}))
            .is_some()
    );
    assert!(
        opaque_reasoning(&json!({"type":"reasoning","id":"rs_1","encrypted_content":""})).is_none()
    );
    assert!(opaque_reasoning(
        &json!({"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"Plan"}]})
    ).is_none());
}

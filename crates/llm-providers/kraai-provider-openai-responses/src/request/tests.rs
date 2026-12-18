use super::*;
use serde_json::json;

#[test]
fn only_reasoning_with_encrypted_content_is_opaque() {
    assert!(reasoning_is_opaque(
        &json!({"type":"reasoning","id":"rs_1","encrypted_content":"gAAA"})
    ));
    assert!(!reasoning_is_opaque(
        &json!({"type":"reasoning","id":"rs_1","encrypted_content":""})
    ));
    assert!(!reasoning_is_opaque(
        &json!({"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"Plan"}]})
    ));
}

use super::*;
use serde_json::json;

#[test]
fn encrypted_or_signed_details_are_opaque_and_plain_text_is_not() {
    assert!(is_opaque(&json!({"reasoning_details":[
        {"type":"reasoning.encrypted","data":"opaque"}
    ]})));
    assert!(is_opaque(&json!({"reasoning_details":[
        {"type":"reasoning.text","text":"Plan","signature":"sig"}
    ]})));
    assert!(!is_opaque(&json!({"reasoning_content":"Plan"})));
    assert!(!is_opaque(&json!({"reasoning_details":[
        {"type":"reasoning.text","text":"Plan","signature":""},
        {"type":"reasoning.encrypted","data":""}
    ]})));
}

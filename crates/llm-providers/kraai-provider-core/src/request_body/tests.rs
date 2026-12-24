use super::*;
use serde_json::json;

#[test]
fn items_replace_the_placeholder_where_it_stands() {
    let body = json!({"model": "fixture", "messages": [], "stream": true});
    let mut expected = body.clone();
    expected["messages"] = json!([{"role": "user", "content": "say \"hi\"\n"}]);
    let encoded = encode_request_body(
        body.as_object().unwrap(),
        "messages",
        &expected["messages"].clone(),
    )
    .unwrap();
    assert_eq!(encoded, serde_json::to_vec(&expected).unwrap());
}

use super::*;
use serde_json::{Value, json};

const SWITCHES: ClientFeatures = ClientFeatures {
    notices: false,
    compaction: false,
    boolean_options: true,
};

fn control(definition: Value, value: Option<ModelOptionValue>, client: ClientFeatures) -> Value {
    let definition = serde_json::from_value(definition).unwrap();
    serde_json::to_value(model_option(&definition, value.as_ref(), client)).unwrap()
}

fn names(control: &Value) -> Vec<(&str, &str)> {
    control["options"]
        .as_array()
        .expect("missing choices")
        .iter()
        .map(|choice| {
            (
                choice["value"].as_str().expect("missing value"),
                choice["name"].as_str().expect("missing name"),
            )
        })
        .collect()
}

#[test]
fn a_required_switch_waits_for_an_explicit_choice() {
    let definition = json!({"id":"thinking","label":"Thinking","type":"boolean","required":true});
    let unset = control(definition.clone(), None, SWITCHES);
    assert_eq!(unset["type"], "select");
    assert_eq!(unset["currentValue"], "");
    assert_eq!(
        names(&unset),
        [("", "Choose a value"), ("false", "Off"), ("true", "On")]
    );
    let chosen = control(
        definition.clone(),
        Some(ModelOptionValue::Boolean(false)),
        SWITCHES,
    );
    assert_eq!(chosen["type"], "boolean");
    assert_eq!(chosen["currentValue"], false);
    let select = control(
        definition,
        Some(ModelOptionValue::Boolean(false)),
        ClientFeatures::default(),
    );
    assert_eq!(select["currentValue"], "false");
    assert_eq!(names(&select), [("false", "Off"), ("true", "On")]);
}

#[test]
fn optional_controls_keep_a_default_choice_after_selection() {
    for (definition, value, selected) in [
        (
            json!({"id":"mode","label":"Mode","type":"choice","choices":[{"id":"custom","label":"Custom"}]}),
            ModelOptionValue::Choice("custom".into()),
            "custom",
        ),
        (
            json!({"id":"thinking","label":"Thinking","type":"boolean","binding":{"type":"body","path":"/thinking"}}),
            ModelOptionValue::Boolean(false),
            "false",
        ),
        (
            json!({"id":"budget","label":"Budget","type":"integer","min":0,"max":100,"binding":{"type":"body","path":"/budget"}}),
            ModelOptionValue::Integer(0),
            "0",
        ),
    ] {
        let control = control(definition, Some(value), SWITCHES);
        assert_eq!(control["type"], "select");
        assert_eq!(control["category"], "model_config");
        assert_eq!(control["currentValue"], selected);
        assert_eq!(names(&control).first(), Some(&("", "Default")));
    }
}

#[test]
fn known_options_use_the_ids_and_names_clients_draw() {
    let effort = control(
        json!({"id":"reasoning_effort","label":"Reasoning effort","type":"choice","required":true,
            "choices":[{"id":"low","label":"low"},{"id":"xhigh","label":"xhigh"}]}),
        Some(ModelOptionValue::Choice("low".into())),
        SWITCHES,
    );
    assert_eq!(effort["name"], "Reasoning");
    assert_eq!(effort["category"], "thought_level");
    assert_eq!(names(&effort), [("low", "Low"), ("xhigh", "Extra High")]);

    let context = control(
        json!({"id":"max_context","label":"Context window","type":"choice",
            "choices":[{"id":"272000","label":"272k","description":"$2 in, $10 out"},{"id":"1050000","label":"1.05M"}]}),
        None,
        SWITCHES,
    );
    assert_eq!(context["id"], "contextWindow");
    assert_eq!(context["currentValue"], "272000");
    assert_eq!(names(&context), [("272000", "272k"), ("1050000", "1.05M")]);
    assert_eq!(context["options"][0]["description"], "$2 in, $10 out");

    let speed = control(
        json!({"id":"service_tier","label":"Speed","type":"choice",
            "choices":[{"id":"priority","label":"fast"},{"id":"flex","label":"flex"}]}),
        None,
        SWITCHES,
    );
    assert_eq!(speed["id"], "serviceTier");
    assert_eq!(speed["currentValue"], "default");
    assert_eq!(
        names(&speed),
        [
            ("default", "Standard"),
            ("priority", "Fast"),
            ("flex", "Flex")
        ]
    );

    let pro = json!({"id":"mode:pro","label":"pro","type":"boolean"});
    let switch = control(pro.clone(), None, SWITCHES);
    assert_eq!(switch["name"], "Pro mode");
    assert_eq!(switch["type"], "boolean");
    assert_eq!(switch["currentValue"], false);
    let select = control(pro, None, ClientFeatures::default());
    assert_eq!(select["currentValue"], "false");
    assert_eq!(names(&select), [("false", "Off"), ("true", "On")]);
}

#[test]
fn every_config_id_leads_back_to_its_option() {
    for id in [
        "reasoning_effort",
        "max_context",
        "service_tier",
        "mode:fast",
        "model",
    ] {
        assert_eq!(option_id(&config_id(id)), Some(id));
    }
    assert_eq!(option_id("model"), None);
    assert_eq!(option_id("profile"), None);
}

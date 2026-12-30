use super::*;

fn config(entries: &[(&str, &str)]) -> DynamicConfig {
    entries
        .iter()
        .map(|(key, value)| (String::from(*key), DynamicValue::from(*value)))
        .collect()
}

fn header(config: &DynamicConfig, style: ApiKeyHeader, name: &str) -> Option<String> {
    ApiKeyAuth::resolve(config, style)
        .unwrap()
        .apply(reqwest::Client::new().get("http://127.0.0.1/v1/models"))
        .build()
        .unwrap()
        .headers()
        .get(name)
        .map(|value| value.to_str().unwrap().to_string())
}

fn authorization(config: DynamicConfig) -> Option<String> {
    header(&config, ApiKeyHeader::Bearer, "authorization")
}

#[test]
fn x_api_key_style_sends_the_bare_key_instead_of_a_bearer_token() {
    let config = config(&[("api_key", "fixture-key")]);
    assert_eq!(
        header(&config, ApiKeyHeader::XApiKey, "x-api-key"),
        Some(String::from("fixture-key"))
    );
    assert_eq!(
        header(&config, ApiKeyHeader::XApiKey, "authorization"),
        None
    );
}

#[test]
fn inline_key_wins_over_the_environment_variable() {
    assert_eq!(
        authorization(config(&[
            ("api_key", "fixture-key"),
            ("env_var_api_key", "KRAAI_TEST_UNSET_API_KEY_VARIABLE"),
        ])),
        Some(String::from("Bearer fixture-key"))
    );
}

#[test]
fn environment_variable_supplies_the_key() {
    assert_eq!(
        ApiKeyAuth::resolve(
            &config(&[("env_var_api_key", "PATH")]),
            ApiKeyHeader::Bearer
        )
        .unwrap()
        .api_key,
        Some(std::env::var("PATH").unwrap())
    );
}

#[test]
fn missing_environment_variable_fails_and_names_it() {
    for entries in [
        &[("env_var_api_key", "KRAAI_TEST_UNSET_API_KEY_VARIABLE")][..],
        &[
            ("api_key", "  "),
            ("env_var_api_key", " KRAAI_TEST_UNSET_API_KEY_VARIABLE "),
        ][..],
    ] {
        let error = ApiKeyAuth::resolve(&config(entries), ApiKeyHeader::Bearer)
            .err()
            .unwrap();
        let message = error.to_string();
        assert!(
            message.contains("KRAAI_TEST_UNSET_API_KEY_VARIABLE"),
            "{message}"
        );
        assert!(message.contains("Env Var"), "{message}");
    }
}

#[test]
fn no_key_and_no_environment_variable_sends_no_authorization() {
    for entries in [
        &[][..],
        &[("api_key", "  ")][..],
        &[("env_var_api_key", "  ")][..],
    ] {
        assert_eq!(authorization(config(entries)), None);
    }
}

#[test]
fn model_list_sources_distinguish_accounts_workspaces_and_endpoints() {
    let source = |key: &str, workspace: &str, url: &str| {
        let auth =
            ApiKeyAuth::resolve(&config(&[("api_key", key)]), ApiKeyHeader::XApiKey).unwrap();
        let workspace = HeaderValue::from_str(workspace).unwrap();
        auth.model_list_source("mock", url, Some(&workspace))
    };
    let original = source("fixture-key", "work", "one");
    assert_eq!(original, source("fixture-key", "work", "one"));
    assert_ne!(original, source("rotated", "work", "one"));
    assert_ne!(original, source("fixture-key", "home", "one"));
    assert_ne!(original, source("fixture-key", "work", "two"));
    assert!(!original.contains("fixture-key"));
    assert!(!original.contains("work"));
}

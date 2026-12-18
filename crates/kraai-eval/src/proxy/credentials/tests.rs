use std::collections::BTreeMap;

use super::*;

fn environment(base_url: &str) -> EvalUpstream {
    EvalUpstream {
        base_url: base_url.to_owned(),
        api_key: String::from("key"),
        anthropic_workspace_id: None,
    }
}

#[test]
fn upstream_needs_both_variables_and_a_valid_url() {
    let lookup = |variables: &[(&str, &str)]| {
        let variables = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>();
        EvalUpstream::from_variables(|name| variables.get(name).cloned())
    };
    let upstream = lookup(&[
        (BASE_URL_ENV, "http://127.0.0.1:8080/v1"),
        (API_KEY_ENV, "key"),
    ])
    .unwrap();
    assert!(upstream.base_url == "http://127.0.0.1:8080/v1");
    assert!(upstream.api_key == "key");
    assert!(upstream.anthropic_workspace_id.is_none());
    let scoped = lookup(&[
        (BASE_URL_ENV, "http://127.0.0.1:8080"),
        (API_KEY_ENV, "key"),
        (ANTHROPIC_WORKSPACE_ENV, " wrkspc_test "),
    ])
    .unwrap();
    assert!(scoped.anthropic_workspace_id.as_deref() == Some("wrkspc_test"));
    for (variables, missing) in [
        (&[(API_KEY_ENV, "key")][..], "set KRAAI_EVAL_BASE_URL;"),
        (
            &[(BASE_URL_ENV, "http://127.0.0.1/v1"), (API_KEY_ENV, " ")][..],
            "set KRAAI_EVAL_API_KEY;",
        ),
        (&[][..], "set KRAAI_EVAL_BASE_URL and KRAAI_EVAL_API_KEY;"),
    ] {
        let error = lookup(variables).err().unwrap().to_string();
        assert!(error.starts_with(missing), "{error}");
    }
    assert!(format!("{upstream:?}").contains("127.0.0.1:8080"));
    assert!(!format!("{upstream:?}").contains("key\""));
}

#[test]
fn openai_credentials_send_requests_to_the_base_url() {
    for (base_url, upstream, base_path) in [
        ("http://127.0.0.1:8080/v1/", "http://127.0.0.1:8080", "/v1"),
        ("https://example.invalid", "https://example.invalid", ""),
    ] {
        let credentials = api_key_credentials(ApiFormat::OpenAi, &environment(base_url)).unwrap();
        assert!(credentials.kind() == "openai");
        assert!(credentials.upstream() == upstream);
        assert!(credentials.base_path() == base_path);
        assert!(
            credentials.allowed_paths()
                == BTreeSet::from([
                    format!("{base_path}/chat/completions"),
                    format!("{base_path}/models"),
                    format!("{base_path}/responses"),
                ])
        );
        assert!(credentials.credential_source() == "env:KRAAI_EVAL_API_KEY");
    }
    for base_url in [
        "http://127.0.0.1/v1?x=1",
        "http://user:secret@127.0.0.1/v1",
        "http://user@127.0.0.1/v1",
        "ftp://127.0.0.1/v1",
    ] {
        assert!(api_key_credentials(ApiFormat::OpenAi, &environment(base_url)).is_err());
        assert!(EvalUpstream::new(base_url, "key").is_err());
    }
    for api_key in ["", "  "] {
        assert!(EvalUpstream::new("http://127.0.0.1/v1", api_key).is_err());
    }
}

#[test]
fn anthropic_credentials_keep_the_base_url_as_given() {
    let credentials =
        api_key_credentials(ApiFormat::Anthropic, &environment("http://127.0.0.1:8080")).unwrap();
    assert!(credentials.kind() == "anthropic");
    assert!(credentials.allowed_paths().contains("/v1/messages"));
}

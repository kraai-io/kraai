use std::fs;

use super::*;

#[test]
fn chat_completions_credentials_split_the_provider_base_url() {
    let root = std::env::temp_dir().join(format!(
        "kraai-eval-chat-credentials-{}",
        ulid::Ulid::generate()
    ));
    fs::create_dir(&root).unwrap();
    let source = root.join("providers.toml");
    for (base_url, upstream, base_path) in [
        ("http://127.0.0.1:8080/v1/", "http://127.0.0.1:8080", "/v1"),
        ("https://example.invalid", "https://example.invalid", ""),
    ] {
        fs::write(
            &source,
            format!(
                "[[provider]]\nid = 'local'\ntype = 'openai-chat-completions'\napi_key = 'key'\nbase_url = '{base_url}'\n"
            ),
        ).unwrap();
        let credentials = ProxyCredentialRequest::KraaiProvider {
            kind: KraaiProviderKind::ChatCompletions,
            provider: KraaiProviderConfigRequest::new(source.clone(), None),
        }
        .resolve()
        .unwrap();
        assert!(credentials.upstream() == upstream);
        assert!(credentials.base_path() == base_path);
        assert!(
            credentials.allowed_paths()
                == BTreeSet::from([
                    format!("{base_path}/chat/completions"),
                    format!("{base_path}/models"),
                ])
        );
        assert!(credentials.credential_source() == "kraai-provider:local");
    }
    for base_url in [
        "http://127.0.0.1/v1?x=1",
        "http://user:secret@127.0.0.1/v1",
        "http://user@127.0.0.1/v1",
    ] {
        fs::write(
            &source,
            format!(
                "[[provider]]\nid = 'local'\ntype = 'openai-chat-completions'\napi_key = 'key'\nbase_url = '{base_url}'\n"
            ),
        ).unwrap();
        assert!(
            ProxyCredentialRequest::KraaiProvider {
                kind: KraaiProviderKind::ChatCompletions,
                provider: KraaiProviderConfigRequest::new(source.clone(), None),
            }
            .resolve()
            .is_err()
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn responses_credentials_default_to_the_openai_api_and_only_allow_responses() {
    let root = std::env::temp_dir().join(format!(
        "kraai-eval-responses-credentials-{}",
        ulid::Ulid::generate()
    ));
    fs::create_dir(&root).unwrap();
    let source = root.join("providers.toml");
    for (base_url, upstream, base_path) in [
        ("", "https://api.openai.com", "/v1"),
        (
            "base_url = 'http://127.0.0.1:8080/proxy/v1'\n",
            "http://127.0.0.1:8080",
            "/proxy/v1",
        ),
    ] {
        fs::write(
            &source,
            format!("[[provider]]\nid = 'openai'\ntype = 'openai-responses'\napi_key = 'key'\n{base_url}"),
        )
        .unwrap();
        let credentials = ProxyCredentialRequest::KraaiProvider {
            kind: KraaiProviderKind::Responses,
            provider: KraaiProviderConfigRequest::new(source.clone(), None),
        }
        .resolve()
        .unwrap();
        assert!(credentials.kind() == "openai-responses");
        assert!(credentials.upstream() == upstream);
        assert!(
            credentials.allowed_paths()
                == BTreeSet::from([
                    format!("{base_path}/models"),
                    format!("{base_path}/responses"),
                ])
        );
        assert!(credentials.credential_source() == "kraai-provider:openai");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn openai_credentials_send_requests_to_the_base_url() {
    for (base_url, upstream, base_path) in [
        (None, "https://api.openai.com", "/v1"),
        (
            Some("http://127.0.0.1:8080/v1/"),
            "http://127.0.0.1:8080",
            "/v1",
        ),
    ] {
        let credentials = ProxyCredentialRequest::ApiKey {
            format: ApiFormat::OpenAi,
            credential_env: String::from("PATH"),
            base_url: base_url.map(str::to_owned),
        }
        .resolve()
        .unwrap();
        assert!(credentials.upstream() == upstream);
        assert!(credentials.base_path() == base_path);
        assert!(credentials.allowed_paths().contains("/v1/responses"));
    }
    assert!(
        ProxyCredentialRequest::ApiKey {
            format: ApiFormat::OpenAi,
            credential_env: String::from("PATH"),
            base_url: Some(String::from("http://user:secret@127.0.0.1/v1")),
        }
        .resolve()
        .is_err()
    );
}

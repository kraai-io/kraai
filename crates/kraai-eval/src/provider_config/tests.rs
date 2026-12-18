use super::*;

fn temporary_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("kraai-eval-{name}-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    root
}

fn materialized(config: &KraaiProviderConfig, max_context: Option<u64>) -> String {
    let root = temporary_root("provider-config");
    let path = config
        .materialize(&root, "http://127.0.0.1:1234/v1", max_context)
        .unwrap();
    let rendered = fs::read_to_string(path).unwrap();
    assert!(root.join(".kraai-eval/agents.toml").is_file());
    fs::remove_dir_all(root).unwrap();
    rendered
}

#[test]
fn responses_provider_reads_the_proxy_token_from_openai_api_key() {
    let config = KraaiProviderConfig::new(KraaiProviderKind::OpenaiResponses, "gpt-test");
    let expected: ProviderManagerConfig = toml::from_str(
        "[[provider]]\nid = 'eval'\ntype = 'openai-responses'\nbase_url = 'http://127.0.0.1:1234/v1'\nenv_var_api_key = 'OPENAI_API_KEY'\n\n[[model]]\nid = 'gpt-test'\nprovider_id = 'eval'\n",
    )
    .unwrap();
    let rendered: ProviderManagerConfig = toml::from_str(&materialized(&config, None)).unwrap();
    assert!(toml::to_string(&rendered).unwrap() == toml::to_string(&expected).unwrap());
    assert!(
        config.environment("token")
            == BTreeMap::from([(String::from("OPENAI_API_KEY"), String::from("token"))])
    );
}

#[test]
fn anthropic_provider_adds_the_api_version_to_the_proxy_url() {
    let config = KraaiProviderConfig::new(KraaiProviderKind::AnthropicMessages, "claude-test");
    let rendered = materialized(&config, None);
    assert!(rendered.contains("type = \"anthropic-messages\""));
    assert!(rendered.contains("base_url = \"http://127.0.0.1:1234/v1/v1\""));
    assert!(rendered.contains("env_var_api_key = \"ANTHROPIC_API_KEY\""));
    assert!(
        config
            .environment("token")
            .contains_key("ANTHROPIC_API_KEY")
    );
}

#[test]
fn codex_provider_reads_the_proxy_token_from_its_own_variable() {
    let config = KraaiProviderConfig::new(KraaiProviderKind::OpenaiCodex, "gpt-test");
    let rendered = materialized(&config, None);
    assert!(rendered.contains("type = \"openai-codex\""));
    assert!(rendered.contains("proxy_token_env = \"KRAAI_EVAL_CODEX_PROXY_TOKEN\""));
    assert!(
        config
            .environment("token")
            .contains_key("KRAAI_EVAL_CODEX_PROXY_TOKEN")
    );
}

#[test]
fn task_context_limit_caps_the_evaluated_model() {
    let config = KraaiProviderConfig::new(KraaiProviderKind::OpenaiResponses, "small");
    let rendered: ProviderManagerConfig =
        toml::from_str(&materialized(&config, Some(4000))).unwrap();
    let limit = rendered
        .models
        .iter()
        .find(|model| model.id.as_str() == "small")
        .and_then(|model| model.config.get(MAX_CONTEXT_KEY))
        .and_then(DynamicValue::as_integer);
    assert!(limit == Some(4000));
}

#[test]
fn digest_depends_on_the_provider_type_but_not_the_proxy_url() {
    let responses = KraaiProviderConfig::new(KraaiProviderKind::OpenaiResponses, "gpt-test");
    let codex = KraaiProviderConfig::new(KraaiProviderKind::OpenaiCodex, "gpt-test");
    assert!(responses.digest().unwrap() == responses.digest().unwrap());
    assert!(responses.digest().unwrap() != codex.digest().unwrap());
}

#[test]
fn eval_agent_profile_variants_are_eval_coding_without_their_commands() {
    let file: toml::Table = toml::from_str(EVAL_AGENT_PROFILES).unwrap();
    let profiles = file
        .get("profiles")
        .and_then(toml::Value::as_array)
        .unwrap();
    let profile = |id: &str| {
        let mut profile = profiles
            .iter()
            .filter_map(toml::Value::as_table)
            .find(|profile| profile.get("id").and_then(toml::Value::as_str) == Some(id))
            .unwrap()
            .clone();
        profile.remove("id");
        profile
    };
    let open_files = ["kraai-open-files", "kraai-close-files"];
    for (id, removed) in [
        ("eval-coding-no-web", &["kraai-web-search"][..]),
        ("eval-coding-no-open-file-tool", &open_files[..]),
        (
            "eval-coding-no-open-file-tool-no-web",
            &["kraai-web-search", open_files[0], open_files[1]][..],
        ),
    ] {
        let mut variant = profile(id);
        let commands = variant
            .remove("commands")
            .and_then(|commands| {
                commands
                    .try_into::<std::collections::HashSet<String>>()
                    .ok()
            })
            .unwrap();
        let mut expected = kraai_commands::command_id_set();
        for command in removed {
            assert!(expected.remove(*command), "{command}");
        }
        assert!(commands == expected, "{id}");
        assert!(variant == profile("eval-coding"), "{id}");
    }
}

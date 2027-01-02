use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let directory =
            std::env::temp_dir().join(format!("kraai-eval-harness-{}", ulid::Ulid::generate()));
        fs::create_dir(&directory).unwrap();
        Self(directory)
    }

    fn executable(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn profile(name: &str) -> HarnessProfile {
    HarnessProfile::load(&crate::eval_assets_directory().join("harnesses").join(name)).unwrap()
}

fn kraai() -> HarnessProfile {
    profile("kraai-openai-responses.toml")
}

#[test]
fn resolves_relative_profile_programs_and_preserves_argument_boundaries() {
    let fixture = Fixture::new();
    let executable = fixture.executable("agent with spaces", "#!/bin/sh\nexit 0\n");
    let helper = fixture.executable("helper", "#!/bin/sh\nexit 0\n");
    let path = fixture.0.join("harness.toml");
    fs::write(
        &path,
        r#"schema_version = 1
name = "custom"
program = "./agent with spaces"
programs = ["./helper", "sh"]
args = ["--model={model}", "{prompt}", "{model}", "{base_url}"]
proxy = "openai"
"#,
    )
    .unwrap();
    let profile = HarnessProfile::load(&path).unwrap();
    let resolved = profile
        .resolve("model with spaces", None, false, None)
        .unwrap();
    assert!(resolved.program == executable.canonicalize().unwrap());
    assert!(resolved.programs[0] == helper);
    assert!(resolved.name == "custom");
    assert!(resolved.model_label() == "model with spaces");
    assert!(
        resolved.args
            == [
                "--model=model with spaces",
                "{prompt}",
                "model with spaces",
                "{base_url}",
            ]
    );
    assert!(profile.proxy == ProxyKind::Openai);
}

#[test]
fn version_is_the_program_sha256() {
    let fixture = Fixture::new();
    let program = fixture.executable("agent", "abc");
    let profile = kraai();
    let initial = profile
        .resolve("test-model", None, false, Some(&program))
        .unwrap();
    assert!(initial.version == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    fs::write(&program, "#!/bin/sh\nexit 1\n").unwrap();
    let changed = profile
        .resolve("test-model", None, false, Some(&program))
        .unwrap();
    assert!(initial.version != changed.version);
}

#[test]
fn version_changes_with_the_programs_a_harness_needs() {
    let fixture = Fixture::new();
    let program = fixture.executable("agent", "abc");
    let helper = fixture.executable("helper", "before");
    let version = |programs: &[&PathBuf]| {
        HarnessProfile {
            programs: programs.iter().copied().cloned().collect(),
            ..kraai()
        }
        .resolve("test-model", None, false, Some(&program))
        .unwrap()
        .version
    };
    let alone = version(&[]);
    let before = version(&[&helper]);
    assert!(before == version(&[&helper]));
    fs::write(&helper, "after").unwrap();
    let after = version(&[&helper]);
    assert!(alone != before && before != after);
}

#[test]
fn reasoning_args_come_first_and_only_with_reasoning() {
    let program = std::env::current_exe().unwrap();
    let profile = kraai();
    let plain = profile
        .resolve("test-model", None, false, Some(&program))
        .unwrap();
    assert!(plain.args.first().map(String::as_str) == Some("--agent-profile"));
    assert!(plain.model_label() == "test-model");
    let high = profile
        .resolve("test-model", Some("high"), false, Some(&program))
        .unwrap();
    assert!(
        high.args.get(..3)
            == Some(
                &[
                    String::from("--option"),
                    String::from("reasoning_effort=high"),
                    String::from("--agent-profile"),
                ][..]
            )
    );
    assert!(high.model_label() == "test-model-high");
    let without = HarnessProfile {
        reasoning_args: Vec::new(),
        ..profile
    };
    assert!(
        without
            .resolve("test-model", Some("high"), false, Some(&program))
            .is_err()
    );
}

#[test]
fn web_access_picks_web_args_or_no_web_args() {
    let program = std::env::current_exe().unwrap();
    let profile = kraai();
    let agent_profile = |web| {
        let args = profile
            .resolve("test-model", None, web, Some(&program))
            .unwrap()
            .args;
        args.iter()
            .skip_while(|arg| *arg != "--agent-profile")
            .nth(1)
            .cloned()
    };
    assert!(agent_profile(true).as_deref() == Some("eval-coding"));
    assert!(agent_profile(false).as_deref() == Some("eval-coding-no-web"));
}

#[test]
fn resolves_bare_program_on_path() {
    let profile = HarnessProfile {
        program: PathBuf::from("sh"),
        ..kraai()
    };
    let resolved = profile.resolve("test-model", None, false, None).unwrap();
    assert!(resolved.program.is_absolute());
    assert!(is_executable(&resolved.program));
}

#[test]
fn rejects_invalid_profiles_and_models_before_program_resolution() {
    let profile = HarnessProfile {
        program: std::env::current_exe().unwrap(),
        ..kraai()
    };
    for invalid in [
        HarnessProfile {
            schema_version: 2,
            ..profile.clone()
        },
        HarnessProfile {
            name: String::from(" "),
            ..profile.clone()
        },
        HarnessProfile {
            program: PathBuf::new(),
            ..profile.clone()
        },
        HarnessProfile {
            args: vec![String::from("{reasoning}")],
            ..profile.clone()
        },
        HarnessProfile {
            reasoning_args: vec![String::from("--effort")],
            ..profile.clone()
        },
        HarnessProfile {
            no_web_args: vec![String::from("{reasoning}")],
            ..profile.clone()
        },
        HarnessProfile {
            proxy: ProxyKind::CodexSubscription,
            ..profile.clone()
        },
        HarnessProfile {
            kraai_provider: Some(KraaiProviderKind::OpenaiCodex),
            ..profile.clone()
        },
        HarnessProfile {
            env: BTreeMap::from([(String::from("INVALID=NAME"), String::from("value"))]),
            ..profile.clone()
        },
        HarnessProfile {
            env: BTreeMap::from([(String::from("EFFORT"), String::from("{reasoning}"))]),
            ..profile.clone()
        },
        HarnessProfile {
            env: BTreeMap::from([(String::from("NAME"), String::from("a\0b"))]),
            ..profile.clone()
        },
        HarnessProfile {
            files: BTreeMap::from([(String::from("config"), String::from("{reasoning}"))]),
            ..profile.clone()
        },
        HarnessProfile {
            reasoning_files: BTreeMap::from([(String::from("config"), String::from("effort"))]),
            ..profile.clone()
        },
        HarnessProfile {
            files: BTreeMap::from([(String::from("config"), String::new())]),
            reasoning_files: BTreeMap::from([(
                String::from("config"),
                String::from("{reasoning}"),
            )]),
            ..profile.clone()
        },
    ] {
        assert!(invalid.resolve("test-model", None, false, None).is_err());
    }
    for path in [
        "",
        "/etc/config",
        "../config",
        "a/../config",
        "a//config",
        "./config",
        "a\\config",
    ] {
        let invalid = HarnessProfile {
            files: BTreeMap::from([(String::from(path), String::new())]),
            ..profile.clone()
        };
        assert!(invalid.resolve("test-model", None, false, None).is_err());
    }
    assert!(profile.resolve(" ", None, false, None).is_err());
    for model in ["model\0name", "model\"name", "model\\name"] {
        assert!(profile.resolve(model, None, false, None).is_err());
    }
    assert!(
        profile
            .resolve("model-{prompt}", None, false, None)
            .is_err()
    );
    assert!(
        profile
            .resolve("model", Some("{prompt}"), false, None)
            .is_err()
    );
}

#[test]
fn rejects_unavailable_runtime_placeholders() {
    let program = std::env::current_exe().unwrap();
    for placeholder in ["{provider_id}", "{provider_config}", "{base_url}"] {
        let profile = HarnessProfile {
            program: program.clone(),
            args: vec![format!("--option={placeholder}")],
            proxy: ProxyKind::None,
            kraai_provider: None,
            ..kraai()
        };
        assert!(profile.resolve("test-model", None, false, None).is_err());
    }
    for placeholder in ["{base_url}", "{api_key}"] {
        let profile = HarnessProfile {
            program: program.clone(),
            env: BTreeMap::from([(String::from("TOKEN"), String::from(placeholder))]),
            proxy: ProxyKind::None,
            kraai_provider: None,
            ..kraai()
        };
        assert!(profile.resolve("test-model", None, false, None).is_err());
    }
    let profile = HarnessProfile {
        program,
        files: BTreeMap::from([(String::from("config"), String::from("{base_url}"))]),
        proxy: ProxyKind::None,
        kraai_provider: None,
        ..kraai()
    };
    assert!(profile.resolve("test-model", None, false, None).is_err());
}

#[test]
fn resolves_the_programs_a_harness_needs_and_rejects_missing_ones() {
    let fixture = Fixture::new();
    let program = fixture.executable("agent", "#!/bin/sh\n");
    let resolve = |needed: &str| {
        HarnessProfile {
            programs: vec![PathBuf::from(needed)],
            ..kraai()
        }
        .resolve("test-model", None, false, Some(&program))
    };
    let programs = resolve("sh").unwrap().programs;
    assert!(programs.len() == 1 && programs.iter().all(|program| program.is_absolute()));
    assert!(resolve("absent-program").is_err());
}

#[test]
fn rejects_non_executable_programs() {
    let fixture = Fixture::new();
    let program = fixture.0.join("agent");
    fs::write(&program, "not executable").unwrap();
    let profile = kraai();
    assert!(
        profile
            .resolve("test-model", None, false, Some(&fixture.0))
            .is_err()
    );
    #[cfg(unix)]
    assert!(
        profile
            .resolve("test-model", None, false, Some(&program))
            .is_err()
    );
    assert!(
        profile
            .resolve("test-model", None, false, Some(&fixture.0.join("absent")))
            .is_err()
    );
}

#[test]
fn claude_code_profile_sends_every_model_request_to_the_evaluated_model() {
    let profile = profile("claude-code.toml");
    assert!(profile.proxy == ProxyKind::Anthropic);
    assert!(
        profile.env
            == BTreeMap::from([
                (
                    String::from("ANTHROPIC_AUTH_TOKEN"),
                    String::from("{api_key}")
                ),
                (
                    String::from("ANTHROPIC_BASE_URL"),
                    String::from("{base_url}")
                ),
            ])
    );
    let program = std::env::current_exe().unwrap();
    let resolved = profile
        .resolve("test/model:free", Some("low"), false, Some(&program))
        .unwrap();
    assert!(resolved.args.starts_with(&[
        String::from("--effort"),
        String::from("low"),
        String::from("--disallowedTools"),
        String::from("WebFetch"),
    ]));
    assert!(
        !profile
            .resolve("test/model:free", None, true, Some(&program))
            .unwrap()
            .args
            .contains(&String::from("--disallowedTools"))
    );
    let settings = resolved
        .args
        .iter()
        .skip_while(|arg| *arg != "--settings")
        .nth(1)
        .unwrap();
    let settings: serde_json::Value = serde_json::from_str(settings).unwrap();
    let env = settings
        .get("env")
        .and_then(serde_json::Value::as_object)
        .unwrap();
    for name in [
        "ANTHROPIC_DEFAULT_FABLE_MODEL",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "CLAUDE_CODE_SUBAGENT_MODEL",
    ] {
        assert!(env.get(name).and_then(serde_json::Value::as_str) == Some("test/model:free"));
    }
    assert!(settings.pointer("/permissions/deny") == Some(&serde_json::json!(["WebSearch"])));
}

#[test]
fn kraai_profiles_pick_the_provider_type_that_matches_their_proxy() {
    let program = std::env::current_exe().unwrap();
    for (name, kind, proxy) in [
        (
            "kraai-openai-responses.toml",
            KraaiProviderKind::OpenaiResponses,
            ProxyKind::Openai,
        ),
        (
            "kraai-openai-codex.toml",
            KraaiProviderKind::OpenaiCodex,
            ProxyKind::CodexSubscription,
        ),
        (
            "kraai-anthropic-messages.toml",
            KraaiProviderKind::AnthropicMessages,
            ProxyKind::Anthropic,
        ),
    ] {
        let profile = profile(name);
        assert!(profile.kraai_provider == Some(kind));
        assert!(profile.proxy == proxy);
        let resolved = profile
            .resolve("test-model", None, false, Some(&program))
            .unwrap();
        assert!(resolved.kraai_provider == Some(KraaiProviderConfig::new(kind, "test-model")));
        assert!(resolved.env.is_empty());
    }
}

#[test]
fn env_fills_the_model_and_leaves_the_proxy_placeholders_for_the_run() {
    let profile = HarnessProfile {
        program: std::env::current_exe().unwrap(),
        env: BTreeMap::from([(
            String::from("AGENT_CONFIG"),
            String::from("{model} {base_url} {api_key}"),
        )]),
        ..kraai()
    };
    let resolved = profile.resolve("test-model", None, false, None).unwrap();
    assert!(
        resolved.env
            == BTreeMap::from([(
                String::from("AGENT_CONFIG"),
                String::from("test-model {base_url} {api_key}"),
            )])
    );
}

#[test]
fn api_key_profiles_give_the_harness_the_proxy_token() {
    for name in ["codex-api-key.toml", "pi.toml", "opencode.toml"] {
        assert!(
            profile(name).env.get("OPENAI_API_KEY").map(String::as_str) == Some("{api_key}"),
            "{name}"
        );
    }
    assert!(
        profile("codex.toml")
            .env
            .get("KRAAI_EVAL_CODEX_PROXY_TOKEN")
            .map(String::as_str)
            == Some("{api_key}")
    );
}

#[test]
fn reasoning_files_are_written_only_with_reasoning() {
    let profile = HarnessProfile {
        program: std::env::current_exe().unwrap(),
        files: BTreeMap::from([(
            String::from(".config/agent/config.json"),
            String::from("{model} {base_url}"),
        )]),
        reasoning_files: BTreeMap::from([(
            String::from(".config/agent/effort.json"),
            String::from("{model} {reasoning}"),
        )]),
        ..kraai()
    };
    let plain = profile.resolve("test-model", None, false, None).unwrap();
    assert!(
        plain.files
            == BTreeMap::from([(
                String::from(".config/agent/config.json"),
                String::from("test-model {base_url}"),
            )])
    );
    let high = profile
        .resolve("test-model", Some("high"), false, None)
        .unwrap();
    assert!(
        high.files
            .get(".config/agent/effort.json")
            .map(String::as_str)
            == Some("test-model high")
    );
}

fn rendered_json(resolved: &ResolvedHarness, path: &str) -> serde_json::Value {
    let contents = resolved
        .files
        .get(path)
        .unwrap()
        .replace("{base_url}", "http://proxy.invalid/v1");
    serde_json::from_str(&contents).unwrap()
}

#[test]
fn pi_profile_routes_the_openai_provider_through_the_proxy() {
    let profile = profile("pi.toml");
    assert!(profile.proxy == ProxyKind::Openai);
    let resolved = profile
        .resolve(
            "test-model",
            Some("high"),
            false,
            Some(&std::env::current_exe().unwrap()),
        )
        .unwrap();
    assert!(
        resolved
            .args
            .starts_with(&[String::from("--thinking"), String::from("high")])
    );
    assert!(
        resolved
            .args
            .ends_with(&[String::from("--"), String::from("{prompt}")])
    );
    assert!(
        rendered_json(&resolved, ".pi/agent/models.json").pointer("/providers/openai/baseUrl")
            == Some(&serde_json::json!("http://proxy.invalid/v1"))
    );
}

#[test]
fn opencode_profile_sends_every_request_to_the_evaluated_model_through_the_proxy() {
    let profile = profile("opencode.toml");
    assert!(profile.proxy == ProxyKind::Openai);
    let program = std::env::current_exe().unwrap();
    let resolved = profile
        .resolve("test-model", Some("high"), false, Some(&program))
        .unwrap();
    assert!(
        resolved
            .args
            .starts_with(&["run", "--agent", "eval-no-web"].map(String::from))
    );
    let config = rendered_json(&resolved, ".config/opencode/opencode.json");
    assert!(
        config.pointer("/provider/openai/options/baseURL")
            == Some(&serde_json::json!("http://proxy.invalid/v1"))
    );
    assert!(
        config.pointer("/provider/openai/options/transport") == Some(&serde_json::json!("http"))
    );
    assert!(config.get("small_model") == Some(&serde_json::json!("openai/test-model")));
    assert!(config.pointer("/agent/title/disable") == Some(&serde_json::json!(true)));
    assert!(
        config.pointer("/agent/eval-no-web/permission/webfetch")
            == Some(&serde_json::json!("deny"))
    );
    assert!(config.pointer("/agent/eval/permission").is_none());
    assert!(
        rendered_json(&resolved, ".config/opencode/opencode.jsonc")
            .pointer("/provider/openai/models/test-model/options/reasoningEffort")
            == Some(&serde_json::json!("high"))
    );
    let web = profile
        .resolve("test-model", None, true, Some(&program))
        .unwrap();
    assert!(
        web.args
            .starts_with(&["run", "--agent", "eval"].map(String::from))
    );
    assert!(!web.files.contains_key(".config/opencode/opencode.jsonc"));
}

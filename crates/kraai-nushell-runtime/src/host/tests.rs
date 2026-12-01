use super::*;

#[test]
fn unresolved_startup_paths_fail_inherited_startup_but_allow_clean_startup() {
    for environment in [
        nu_config::TestEnv::new(Default::default()),
        nu_config::TestEnv::new(std::collections::HashMap::from([(
            "XDG_CONFIG_HOME".to_owned(),
            "relative".to_owned(),
        )]))
        .with_home_dir(std::env::temp_dir()),
    ] {
        let mut engine = EngineState::new();
        let error = configure_startup_paths(&mut engine, NushellStartup::Inherit, &environment);
        assert!(matches!(
            error,
            Err(HostError::Initialization(message))
                if message.contains("unable to resolve startup paths")
        ));
        assert!(configure_startup_paths(&mut engine, NushellStartup::Clean, &environment).is_ok());
        assert!(!engine.config_dirs.is_resolved());
    }
}

#[test]
fn scripts_cannot_start_background_jobs() {
    let engine = default_engine();
    for name in ["job", "job spawn", "job list", "job kill", "job recv"] {
        assert!(engine.find_decl(name.as_bytes(), &[]).is_none(), "{name}");
    }
    assert!(
        engine
            .get_decls_sorted(true)
            .iter()
            .all(|(name, _)| !is_job_command(name))
    );
    assert!(engine.find_decl(b"par-each", &[]).is_some());
}

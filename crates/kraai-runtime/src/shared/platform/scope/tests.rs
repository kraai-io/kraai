use super::*;

#[test]
fn ordinary_paths_work_without_systemd_254_and_dollars_stay_literal() {
    let flag = "--expand-environment=no";
    let program = Path::new("/bin/client");
    let root = Path::new("/tmp/state");
    let ordinary = command(program, root, None);
    assert!(
        !ordinary
            .get_args()
            .any(|arg| arg.to_string_lossy().contains("OOMPolicy"))
    );
    assert!(!ordinary.get_args().any(|arg| arg == flag));
    assert!(ordinary.get_args().any(|arg| arg == "--slice-inherit"));
    for special in [
        command(program, Path::new("/tmp/${HOME}"), Some("continue")),
        command(Path::new("/bin/$$client"), root, Some("continue")),
    ] {
        assert!(special.get_args().any(|arg| arg == flag));
        assert!(
            special
                .get_args()
                .any(|arg| arg == "--property=OOMPolicy=continue")
        );
    }
}

#[test]
fn scope_limits_distinguish_disabled_controllers_and_finite_budgets() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    assert_eq!(limit(path, "cpu.max").unwrap(), None);
    for (value, expected) in [
        ("max 100000\n", None),
        ("25000 100000\n", Some("25000")),
        ("", None),
        ("0\n", Some("0")),
        ("512\n", Some("512")),
    ] {
        std::fs::write(path.join("cpu.max"), value).unwrap();
        assert_eq!(limit(path, "cpu.max").unwrap().as_deref(), expected);
    }
}

#[tokio::test]
async fn a_finite_zswap_limit_keeps_the_server_in_the_launcher_scope() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    std::fs::write(path.join("cgroup.procs"), "").unwrap();
    let lookup = async |_: &str, _: Option<&str>| Some("continue".to_owned());
    for value in ["0", "4096"] {
        std::fs::write(path.join("memory.zswap.max"), value).unwrap();
        assert!(prepare_scope(path, lookup).await.is_none());
    }
    std::fs::write(path.join("memory.zswap.max"), "max").unwrap();
    assert!(matches!(
        prepare_scope(path, lookup).await,
        Some(Launcher::Scoped { oom_policy: Some(policy) }) if policy == "continue"
    ));
}

#[tokio::test]
async fn failed_policy_lookup_is_not_an_older_manager_without_the_property() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    std::fs::write(path.join("cgroup.procs"), "").unwrap();
    for result in [None, Some("unknown")] {
        let lookup = async |name: &str, _: Option<&str>| {
            assert_eq!(name, "OOMPolicy");
            result.map(str::to_owned)
        };
        assert!(prepare_scope(path, lookup).await.is_none());
    }
    let unsupported = async |_: &str, _: Option<&str>| Some(String::new());
    assert!(matches!(
        prepare_scope(path, unsupported).await,
        Some(Launcher::Scoped { oom_policy: None })
    ));
}

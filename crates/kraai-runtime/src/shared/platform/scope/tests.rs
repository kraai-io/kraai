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

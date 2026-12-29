use super::*;

#[test]
fn path_replacement_respects_platform_case_sensitivity() {
    let mut environment = BTreeMap::from([
        (String::from("Path"), String::from("inherited")),
        (String::from("paTH"), String::from("mixed")),
        (String::from("PATH"), String::from("old")),
        (String::from("KRAAI_TEST"), String::from("preserved")),
    ]);

    set_path(&mut environment, String::from("packaged"));

    let mut expected = BTreeMap::from([
        (String::from("PATH"), String::from("packaged")),
        (String::from("KRAAI_TEST"), String::from("preserved")),
    ]);
    if !cfg!(windows) {
        expected.insert(String::from("Path"), String::from("inherited"));
        expected.insert(String::from("paTH"), String::from("mixed"));
    }
    assert_eq!(environment, expected);
}

#[test]
fn client_variables_replace_instead_of_extending_the_process_environment() {
    let client = BTreeMap::from([
        ("LANG".into(), "C".into()),
        ("HOME".into(), "client-home".into()),
        ("PATH".into(), "client-bin".into()),
        ("CLIENT_ONLY".into(), "value".into()),
    ]);
    let resolve = |policy| script_environment(policy, PathPolicy::Inherit, Some(&client)).unwrap();
    assert_eq!(resolve(EnvironmentPolicy::Inherit), client);
    let mut expected = client.clone();
    expected.remove("CLIENT_ONLY");
    assert_eq!(resolve(EnvironmentPolicy::AllowList), expected);
    expected.remove("HOME");
    assert_eq!(resolve(EnvironmentPolicy::Minimal), expected);

    let empty = script_environment(
        EnvironmentPolicy::Inherit,
        PathPolicy::Inherit,
        Some(&BTreeMap::new()),
    )
    .unwrap();
    assert_eq!(empty, BTreeMap::from([("PATH".into(), String::new())]));
}

#[test]
fn packaged_path_prepends_only_the_runtime_directory_to_the_client_path() {
    let key = if cfg!(windows) { "Path" } else { "PATH" };
    let client = BTreeMap::from([(key.into(), "client-bin".into())]);
    let resolved = script_environment(
        EnvironmentPolicy::Minimal,
        PathPolicy::Packaged,
        Some(&client),
    )
    .unwrap();
    let executable = std::env::current_exe().unwrap();
    assert_eq!(
        std::env::split_paths(resolved.get("PATH").unwrap()).collect::<Vec<_>>(),
        [executable.parent().unwrap().to_owned(), "client-bin".into()]
    );
}

#[test]
fn client_environment_rejects_invalid_process_entries() {
    for (name, value) in [("", "empty"), ("PATH=other", "entry"), ("NAME", "a\0b")] {
        let client = BTreeMap::from([(name.into(), value.into())]);
        assert!(
            script_environment(
                EnvironmentPolicy::Inherit,
                PathPolicy::Inherit,
                Some(&client)
            )
            .is_err()
        );
    }
}

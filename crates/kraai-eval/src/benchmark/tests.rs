use super::*;

#[test]
fn runner_roots_require_an_actual_store_location() {
    assert!(runner_store_root(Path::new("/tmp/runner")).is_err());
    assert!(runner_store_root(Path::new("/nix/store")).is_err());
    assert!(runner_store_root(Path::new("/nix/store/../secret")).is_err());
    assert!(
        runner_store_root(Path::new("/nix/store/abc-runner/bin/runner")).unwrap()
            == Path::new("/nix/store/abc-runner")
    );
}

#[cfg(unix)]
#[test]
fn listed_programs_are_bundled_under_their_own_names() {
    let Some(bash) = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|directory| directory.join("bash"))
        .filter_map(|program| program.canonicalize().ok())
        .find(|program| runner_store_root(program).is_ok() && program.is_file())
    else {
        return;
    };
    let root = std::env::temp_dir().join(format!("kraai-eval-bundle-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    let helper = root.join("helper");
    std::os::unix::fs::symlink(&bash, &helper).unwrap();
    let runner = PathBuf::from("/nix/store/abc-runner/bin/runner");
    let spec = |programs: Vec<PathBuf>| {
        let roots = std::iter::once(&runner)
            .chain((!programs.is_empty()).then_some(&bash))
            .map(|program| runner_store_root(program).unwrap())
            .collect();
        let bundle = root.join(bundle_name(&roots));
        fs::create_dir_all(&bundle).unwrap();
        fs::write(
            bundle.join("runner.tar.sha256"),
            format!("{}\n", roots.len()),
        )
        .unwrap();
        let harness = ResolvedHarness {
            name: String::from("agent"),
            program: runner.clone(),
            programs,
            args: Vec::new(),
            files: BTreeMap::new(),
            env: BTreeMap::new(),
            kraai_provider: None,
            version: String::new(),
            model: String::from("model"),
            reasoning: None,
        };
        let path = prepare_benchmark_spec(&harness, Vec::new(), &root, &root).unwrap();
        serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap()
    };
    let alone = spec(Vec::new());
    let listed = spec(vec![helper]);
    fs::remove_dir_all(&root).unwrap();
    assert!(alone.get("programs").is_none() && alone["bundle_sha256"] == "1");
    assert!(
        alone["runner_bundle"]
            == root
                .join("abc-runner/runner.tar")
                .to_string_lossy()
                .as_ref()
    );
    assert!(listed["programs"] == serde_json::json!({"helper": bash}));
    assert!(listed["bundle_sha256"] == "2");
}

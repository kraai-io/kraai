use super::*;

#[test]
fn runner_templates_preserve_placeholder_text_inside_prompts() {
    assert_eq!(
        expand_argument(
            "prefix {prompt} {provider_id} {unknown}",
            &[
                ("{prompt}", "Keep {provider_id} literal, including 🦀."),
                ("{provider_id}", "selected")
            ],
        ),
        "prefix Keep {provider_id} literal, including 🦀. selected {unknown}"
    );
}

#[cfg(unix)]
#[test]
fn runner_program_identity_covers_their_names_and_contents() {
    let root = std::env::temp_dir().join(format!("kraai-eval-runner-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    let worker = root.join("worker");
    let helper = root.join("helper");
    std::os::unix::fs::symlink("worker", &helper).unwrap();
    let mut identities = Vec::new();
    for contents in ["before", "after"] {
        fs::write(&worker, contents).unwrap();
        for program in [&worker, &helper] {
            identities.push(runner_program_identity(std::slice::from_ref(program)).unwrap());
        }
    }
    fs::remove_dir_all(root).unwrap();
    identities.sort();
    identities.dedup();
    assert!(identities.len() == 4, "{identities:?}");
}

#[cfg(unix)]
#[test]
fn store_programs_are_identified_by_their_path_alone() {
    let Some(program) = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|directory| directory.join("bash"))
        .filter_map(|program| program.canonicalize().ok())
        .find(|program| program.starts_with(sandbox::NIX_STORE) && program.is_file())
    else {
        return;
    };
    let identity = runner_program_identity(std::slice::from_ref(&program)).unwrap();
    assert!(identity == [program.to_string_lossy()]);
}

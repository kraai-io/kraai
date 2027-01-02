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
fn renamed_runner_programs_keep_their_name_in_the_cache_identity() {
    let root = std::env::temp_dir().join(format!("kraai-eval-runner-{}", ulid::Ulid::generate()));
    fs::create_dir(&root).unwrap();
    let worker = root.join("worker");
    let helper = root.join("helper");
    fs::write(&worker, "").unwrap();
    std::os::unix::fs::symlink("worker", &helper).unwrap();
    let target = worker.canonicalize().unwrap();
    let identity = runner_program_identity(&[worker, helper]).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(identity == [target.clone(), PathBuf::from("helper"), target]);
}

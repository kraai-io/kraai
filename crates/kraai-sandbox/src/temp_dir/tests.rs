use super::*;

struct Base(PathBuf);

impl Base {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "kraai-temp-dir-test-{name}-{}-{}",
            std::process::id(),
            NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("create base directory");
        Self(path)
    }

    fn leftover(&self, name: &str) -> (PathBuf, File) {
        let directory = self.0.join(name);
        std::fs::create_dir(&directory).expect("create leftover directory");
        std::fs::write(directory.join("output"), "leftover").expect("write leftover file");
        let lock = File::create_new(directory.with_extension(LOCK_EXTENSION)).expect("create lock");
        (directory, lock)
    }
}

impl Drop for Base {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn creating_a_directory_removes_ones_whose_owner_died() {
    let base = Base::new("sweep");
    let (abandoned, unlocked) = base.leftover("kraai-sandbox-1-0");
    drop(unlocked);
    let (live, held) = base.leftover("kraai-sandbox-1-1");
    held.try_lock().expect("hold live lock");
    let (unrelated, _) = base.leftover("unrelated-1-2");

    let created = PrivateTempDir::create(Some(&base.0)).expect("create private temp");

    assert!(!abandoned.exists());
    assert!(!abandoned.with_extension(LOCK_EXTENSION).exists());
    assert!(live.join("output").exists());
    assert!(live.with_extension(LOCK_EXTENSION).exists());
    assert!(unrelated.join("output").exists());
    let path = created.path().to_path_buf();
    assert!(path.with_extension(LOCK_EXTENSION).exists());
    drop(created);
    assert!(!path.exists());
    assert!(!path.with_extension(LOCK_EXTENSION).exists());
    drop(held);
}

#[test]
fn a_live_directory_survives_another_sweep_of_its_base() {
    let base = Base::new("live");
    let created = PrivateTempDir::create(Some(&base.0)).expect("create private temp");
    std::fs::write(created.path().join("output"), "live").expect("write live file");
    SWEPT.lock().expect("swept lock").remove(&base.0);

    let _other = PrivateTempDir::create(Some(&base.0)).expect("create second private temp");

    assert!(created.path().join("output").exists());
}

#[cfg(unix)]
#[test]
fn a_directory_that_cannot_be_removed_keeps_its_lock_file() {
    use std::os::unix::fs::PermissionsExt;

    let base = Base::new("stuck");
    let created = PrivateTempDir::create(Some(&base.0)).expect("create private temp");
    let path = created.path().to_path_buf();
    let stuck = path.join("stuck");
    std::fs::create_dir(&stuck).expect("create stuck directory");
    std::fs::write(stuck.join("output"), "stuck").expect("write stuck file");
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500))
        .expect("make directory read-only");

    drop(created);

    assert_eq!(path.exists(), path.with_extension(LOCK_EXTENSION).exists());
    let _ = std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o700));
}

#[test]
fn creating_directories_succeeds_while_other_threads_sweep() {
    let base = Base::new("concurrent-sweep");
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..500 {
                    SWEPT.lock().expect("swept lock").remove(&base.0);
                    let created =
                        PrivateTempDir::create(Some(&base.0)).expect("create private temp");
                    assert!(created.path().with_extension(LOCK_EXTENSION).exists());
                }
            });
        }
    });
}

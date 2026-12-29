use super::*;

#[tokio::test]
async fn loads_only_complete_runtime_keys() {
    let root = tempfile::tempdir().unwrap();
    let dir = directory(root.path());
    std::fs::create_dir(&dir).unwrap();
    let original = Key::create(root.path()).unwrap();
    assert!(Key::load(root.path()).await.unwrap().0 == original.0);
    let path = dir.join("key");
    std::fs::write(&path, &original.0[..31]).unwrap();
    assert!(Key::load(root.path()).await.is_err());
    std::fs::write(&path, original.0.repeat(2)).unwrap();
    assert!(Key::load(root.path()).await.is_err());
}

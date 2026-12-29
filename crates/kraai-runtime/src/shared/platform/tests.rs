use std::fs;
use std::time::Duration;

use kraai_io::fs::create_private_dir_all_in;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{Listener, connect};

#[tokio::test]
async fn multiple_clients_and_rebind_with_a_long_storage_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("r".repeat(160));
    fs::create_dir(&root).unwrap();
    let directory = root.join("shared-runtime");
    create_private_dir_all_in(&root, &directory).unwrap();

    tokio::time::timeout(Duration::from_secs(10), async {
        let mut listener = Listener::bind(&root).await.unwrap();
        let (mut first, mut first_peer) =
            tokio::try_join!(connect(&root), listener.accept()).unwrap();
        let (mut second, mut second_peer) =
            tokio::try_join!(connect(&root), listener.accept()).unwrap();
        first.write_u8(1).await.unwrap();
        second_peer.write_u8(2).await.unwrap();
        assert_eq!(first_peer.read_u8().await.unwrap(), 1);
        assert_eq!(second.read_u8().await.unwrap(), 2);

        drop(listener);
        assert!(fs::read_dir(&directory).unwrap().next().is_none());
        assert!(connect(&root).await.is_err());
        let mut replacement = Listener::bind(&root).await.unwrap();
        let (mut client, mut server) =
            tokio::try_join!(connect(&root), replacement.accept()).unwrap();
        server.write_u8(3).await.unwrap();
        assert_eq!(client.read_u8().await.unwrap(), 3);
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn connecting_preserves_a_stale_endpoint_until_bind() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let directory = root.join("shared-runtime");
    create_private_dir_all_in(&root, &directory).unwrap();
    let listener = Listener::bind(&root).await.unwrap();
    let endpoint = fs::read_dir(&directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let saved = directory.join("saved");
    fs::rename(&endpoint, &saved).unwrap();
    drop(listener);
    fs::rename(saved, &endpoint).unwrap();

    assert!(connect(&root).await.is_err());
    assert!(endpoint.try_exists().unwrap());
    let mut listener = Listener::bind(&root).await.unwrap();
    let _pair = tokio::try_join!(connect(&root), listener.accept()).unwrap();
    drop(listener);
    assert!(!endpoint.try_exists().unwrap());
}

#[cfg(unix)]
#[tokio::test]
async fn private_socket_cannot_replace_a_regular_file() {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let directory = root.join("shared-runtime");
    create_private_dir_all_in(&root, &directory).unwrap();
    let listener = Listener::bind(&root).await.unwrap();
    let endpoint = directory.join("runtime.sock");
    let metadata = fs::symlink_metadata(&endpoint).unwrap();
    assert!(metadata.file_type().is_socket());
    assert_eq!(metadata.mode() & 0o777, 0o600);
    fs::remove_file(&endpoint).unwrap();
    fs::write(&endpoint, b"keep").unwrap();
    drop(listener);
    assert!(Listener::bind(&root).await.is_err());
    assert_eq!(fs::read(&endpoint).unwrap(), b"keep");
}

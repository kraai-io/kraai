use super::*;

#[test]
fn sandbox_launchers_never_receive_client_loader_variables() {
    let shell = BTreeMap::from([
        ("LD_PRELOAD".into(), "library".into()),
        ("DYLD_INSERT_LIBRARIES".into(), "library".into()),
        ("CLIENT_ONLY".into(), "value".into()),
    ]);
    let startup = BTreeMap::from([
        ("PATH".into(), "bin".into()),
        ("HOME".into(), "home".into()),
        ("TMPDIR".into(), "to-replace".into()),
        ("PWD".into(), "to-replace".into()),
    ]);
    let mut launcher = startup.clone();
    launcher.extend(shell.clone());
    let deferred = defer_client_variables(&mut launcher);
    assert_eq!(deferred, shell);
    assert_eq!(launcher, startup);
}

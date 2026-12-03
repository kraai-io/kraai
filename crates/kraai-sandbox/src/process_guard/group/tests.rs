use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::process::Stdio;

use nix::unistd::Pid;

use super::live_members;

#[test]
fn a_member_whose_name_is_not_utf8_is_found() {
    let directory = tempfile::tempdir().unwrap();
    let program = directory.path().join(OsStr::from_bytes(b"sh\xff"));
    std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
    let mut child = std::process::Command::new(&program)
        .arg0("sh")
        .args(["-c", "read line"])
        .stdin(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let group = Pid::from_raw(i32::try_from(child.id()).unwrap());

    let members = live_members(group);

    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(members, vec![group]);
}

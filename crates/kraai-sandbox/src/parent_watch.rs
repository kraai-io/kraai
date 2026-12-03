use std::time::Duration;

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::{Pid, getpgrp, getpid, getppid};

const POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
pub struct Parent(Pid);

impl Parent {
    pub fn current() -> Self {
        Self(getppid())
    }

    pub(crate) fn from_raw(pid: i32) -> Self {
        Self(Pid::from_raw(pid))
    }

    pub(crate) fn is_alive(self) -> bool {
        getppid() == self.0
    }

    pub fn stop_when_it_exits(self) -> std::io::Result<()> {
        self.stop_when_it_exits_after(|| {})
    }

    pub(crate) fn stop_when_it_exits_after(
        self,
        cleanup: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name(String::from("kraai-parent-watch"))
            .spawn(move || {
                while self.is_alive() {
                    std::thread::sleep(POLL_INTERVAL);
                }
                cleanup();
                stop_process_tree();
            })
            .map(drop)
    }
}

pub(crate) fn stop_process_tree() {
    let own = getpid();
    if getpgrp() == own {
        let _ = killpg(own, Signal::SIGKILL);
    }
    let _ = kill(own, Signal::SIGKILL);
}

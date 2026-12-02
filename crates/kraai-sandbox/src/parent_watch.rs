use std::time::Duration;

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::{Pid, getpgrp, getpid, getppid};

const POLL_INTERVAL: Duration = Duration::from_millis(100);

pub struct Parent(Pid);

impl Parent {
    pub fn current() -> Self {
        Self(getppid())
    }

    pub(crate) fn from_raw(pid: i32) -> Self {
        Self(Pid::from_raw(pid))
    }

    /// Once the parent exits, kills this process and, when it leads its process group, the
    /// rest of that group.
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
                while getppid() == self.0 {
                    std::thread::sleep(POLL_INTERVAL);
                }
                cleanup();
                let own = getpid();
                if getpgrp() == own {
                    let _ = killpg(own, Signal::SIGKILL);
                }
                let _ = kill(own, Signal::SIGKILL);
            })
            .map(drop)
    }
}

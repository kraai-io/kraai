use std::time::Duration;

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::{Pid, getpgrp, getpid, getppid};

use crate::background_jobs::BackgroundJobs;

const POLL_INTERVAL: Duration = Duration::from_millis(100);

pub(crate) struct Parent(Pid);

impl Parent {
    pub(crate) fn current() -> Self {
        Self(getppid())
    }

    pub(crate) fn stop_when_it_exits(self, jobs: BackgroundJobs) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name(String::from("kraai-parent-watch"))
            .spawn(move || {
                while getppid() == self.0 {
                    std::thread::sleep(POLL_INTERVAL);
                }
                jobs.stop();
                let own = getpid();
                if getpgrp() == own {
                    let _ = killpg(own, Signal::SIGKILL);
                }
                let _ = kill(own, Signal::SIGKILL);
            })
            .map(drop)
    }
}

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use nu_protocol::engine::Jobs;

#[derive(Clone, Default)]
pub(crate) struct BackgroundJobs(Arc<OnceLock<Arc<Mutex<Jobs>>>>);

impl BackgroundJobs {
    pub(crate) fn track(&self, jobs: Arc<Mutex<Jobs>>) {
        let _ = self.0.set(jobs);
    }

    pub(crate) fn stop(&self) {
        let Some(jobs) = self.0.get() else {
            return;
        };
        let mut jobs = jobs.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(unix)]
        for (_, job) in jobs.iter() {
            if let nu_protocol::engine::Job::Thread(job) = job {
                job.collect_pids().into_iter().for_each(stop_process_group);
            }
        }
        let _ = jobs.kill_all();
    }
}

#[cfg(unix)]
fn stop_process_group(pid: u32) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::{Pid, getpgid, getpgrp};

    let Ok(pid) = i32::try_from(pid).map(Pid::from_raw) else {
        return;
    };
    if let Ok(group) = getpgid(Some(pid))
        && group != getpgrp()
    {
        let _ = killpg(group, Signal::SIGKILL);
    }
}

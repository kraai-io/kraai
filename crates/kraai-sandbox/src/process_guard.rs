use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use process_wrap::tokio::CommandWrap;

pub const PROCESS_GUARD_ARGUMENT: &str = "--kraai-internal-process-guard";

#[derive(Clone, Debug)]
pub struct ProcessGuard {
    #[cfg(unix)]
    executable: PathBuf,
    #[cfg(unix)]
    arguments: Vec<OsString>,
}

impl ProcessGuard {
    pub fn new(executable: PathBuf, arguments: Vec<OsString>) -> Self {
        #[cfg(windows)]
        drop((executable, arguments));
        Self {
            #[cfg(unix)]
            executable,
            #[cfg(unix)]
            arguments,
        }
    }

    #[cfg(unix)]
    pub(crate) fn launch(
        &self,
        program: &OsStr,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        run_marker: Option<&str>,
    ) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.executable);
        command
            .args(&self.arguments)
            .arg(PROCESS_GUARD_ARGUMENT)
            .arg("--parent")
            .arg(std::process::id().to_string());
        if let Some(run_marker) = run_marker {
            command.arg("--seatbelt-run").arg(run_marker);
        }
        command.arg("--").arg(program).args(args);
        command
    }
}

pub fn process_tree(
    program: impl AsRef<OsStr>,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    guard: Option<&ProcessGuard>,
) -> CommandWrap {
    #[cfg(unix)]
    {
        let command = match guard {
            Some(guard) => guard.launch(program.as_ref(), args, None),
            None => {
                let mut command = tokio::process::Command::new(program);
                command.args(args);
                command
            }
        };
        let mut command = CommandWrap::from(command);
        command
            .wrap(process_wrap::tokio::ProcessGroup::leader())
            .wrap(group_kill::KillGroupOnDrop);
        command
    }
    #[cfg(windows)]
    {
        let _ = guard;
        let mut command = tokio::process::Command::new(program);
        command.args(args);
        let mut command = CommandWrap::from(command);
        command
            .wrap(process_wrap::tokio::JobObject)
            .wrap(process_wrap::tokio::KillOnDrop);
        command
    }
}

#[cfg(unix)]
mod group;

#[cfg(unix)]
mod group_kill {
    use std::pin::Pin;
    use std::process::ExitStatus;

    use process_wrap::tokio::{ChildWrapper, CommandWrap, CommandWrapper};

    #[derive(Clone, Copy, Debug)]
    pub(super) struct KillGroupOnDrop;

    impl CommandWrapper for KillGroupOnDrop {
        fn wrap_child(
            &mut self,
            child: Box<dyn ChildWrapper>,
            _core: &CommandWrap,
        ) -> std::io::Result<Box<dyn ChildWrapper>> {
            let group = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .map(nix::unistd::Pid::from_raw);
            Ok(Box::new(GroupChild {
                kill: KillGroup(group),
                inner: child,
            }))
        }
    }

    #[derive(Debug)]
    struct GroupChild {
        kill: KillGroup,
        inner: Box<dyn ChildWrapper>,
    }

    impl ChildWrapper for GroupChild {
        fn inner(&self) -> &dyn ChildWrapper {
            self.inner.as_ref()
        }

        fn inner_mut(&mut self) -> &mut dyn ChildWrapper {
            self.inner.as_mut()
        }

        fn into_inner(self: Box<Self>) -> Box<dyn ChildWrapper> {
            let Self { inner, mut kill } = *self;
            kill.0 = None;
            inner
        }

        fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
            let status = self.inner.try_wait();
            if matches!(status, Ok(Some(_))) {
                self.kill.0 = None;
            }
            status
        }

        fn wait(
            &mut self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<ExitStatus>> + Send + '_>> {
            Box::pin(async move {
                let status = self.inner.wait().await;
                if status.is_ok() {
                    self.kill.0 = None;
                }
                status
            })
        }
    }

    #[derive(Debug)]
    struct KillGroup(Option<nix::unistd::Pid>);

    impl Drop for KillGroup {
        fn drop(&mut self) {
            if let Some(group) = self.0 {
                let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
            }
        }
    }
}

#[cfg(unix)]
pub use guard::run_process_guard;

#[cfg(unix)]
mod guard {
    use std::ffi::OsString;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use nix::sys::resource::{Resource, setrlimit};
    use nix::sys::signal::{SigHandler, Signal, raise, signal};
    use nix::unistd::{dup2_stderr, dup2_stdin, dup2_stdout};

    use crate::parent_watch::Parent;

    // The watcher keeps this until the guard dies, so the program can't start after its cleanup.
    static STARTING: Mutex<()> = Mutex::new(());

    fn starting() -> MutexGuard<'static, ()> {
        STARTING.lock().unwrap_or_else(PoisonError::into_inner)
    }

    struct Request {
        parent: i32,
        #[cfg(target_os = "macos")]
        run_marker: Option<String>,
        program: OsString,
        args: Vec<OsString>,
    }

    impl Request {
        fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Self, String> {
            let mut parent = None;
            #[cfg(target_os = "macos")]
            let mut run_marker = None;
            loop {
                let flag = args.next().ok_or_else(|| String::from("missing program"))?;
                let mut value = || {
                    args.next()
                        .and_then(|value| value.into_string().ok())
                        .ok_or_else(|| format!("{} needs a value", flag.display()))
                };
                match flag.to_str() {
                    Some("--parent") => {
                        parent = Some(
                            value()?
                                .parse::<i32>()
                                .map_err(|error| format!("invalid --parent: {error}"))?,
                        );
                    }
                    #[cfg(target_os = "macos")]
                    Some("--seatbelt-run") => run_marker = Some(value()?),
                    Some("--") => break,
                    _ => return Err(format!("unexpected argument {}", flag.display())),
                }
            }
            Ok(Self {
                parent: parent.ok_or_else(|| String::from("missing --parent"))?,
                #[cfg(target_os = "macos")]
                run_marker,
                program: args.next().ok_or_else(|| String::from("missing program"))?,
                args: args.collect(),
            })
        }
    }

    #[derive(Clone)]
    struct Cleanup {
        #[cfg(target_os = "macos")]
        run_marker: Option<String>,
    }

    impl Cleanup {
        fn run(&self) {
            #[cfg(target_os = "macos")]
            if let Some(run_marker) = &self.run_marker {
                let _ = crate::platform::macos::members::terminate_blocking(run_marker);
            }
        }
    }

    pub fn run_process_guard(args: impl Iterator<Item = OsString>) -> i32 {
        let request = match Request::parse(args) {
            Ok(request) => request,
            Err(message) => {
                report(&message);
                return 64;
            }
        };
        // A graceful shutdown sends SIGTERM to the whole group. Outliving it leaves the program
        // to decide, and keeps the group around for the caller's SIGKILL if it ignores SIGTERM.
        if let Err(error) = signal_hook::flag::register(
            signal_hook::consts::SIGTERM,
            Arc::new(AtomicBool::new(false)),
        ) {
            report(&format!("unable to handle SIGTERM: {error}"));
            return 70;
        }
        let cleanup = Cleanup {
            #[cfg(target_os = "macos")]
            run_marker: request.run_marker,
        };
        let watcher_cleanup = cleanup.clone();
        if let Err(error) = Parent::from_raw(request.parent).stop_when_it_exits_after(move || {
            let held = starting();
            watcher_cleanup.run();
            held
        }) {
            report(&format!("unable to watch the parent process: {error}"));
            return 70;
        }
        let started = starting();
        let mut child = match std::process::Command::new(&request.program)
            .args(&request.args)
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                report(&format!(
                    "unable to start {}: {error}",
                    request.program.display()
                ));
                return 127;
            }
        };
        drop(started);
        release_stdio();
        let status = child.wait();
        cleanup.run();
        super::group::kill_other_members();
        status.map_or(70, exit_like)
    }

    // The caller sees the program close its output only once no other process holds it.
    fn release_stdio() {
        if let Ok(null) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
        {
            let _ = dup2_stdin(&null);
            let _ = dup2_stdout(&null);
            let _ = dup2_stderr(&null);
        }
    }

    #[expect(
        unsafe_code,
        reason = "re-raising a child's signal requires restoring its default action"
    )]
    fn exit_like(status: ExitStatus) -> i32 {
        if let Some(code) = status.code() {
            return code;
        }
        let Some(number) = status.signal() else {
            return 70;
        };
        if let Ok(child_signal) = Signal::try_from(number) {
            let _ = setrlimit(Resource::RLIMIT_CORE, 0, 0);
            // SAFETY: the default action is not a Rust handler, so nothing can observe a
            // partially installed one.
            let _ = unsafe { signal(child_signal, SigHandler::SigDfl) };
            let _ = raise(child_signal);
        }
        128 + number
    }

    fn report(message: &str) {
        use std::io::Write;

        drop(writeln!(
            std::io::stderr().lock(),
            "kraai-process-guard: {message}"
        ));
    }
}

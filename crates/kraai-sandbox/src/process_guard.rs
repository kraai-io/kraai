use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use process_wrap::tokio::{CommandWrap, KillOnDrop};

pub const PROCESS_GUARD_ARGUMENT: &str = "--kraai-internal-process-guard";

/// Starts Kraai's helper executable as the parent of a process tree. The helper kills the tree
/// once the process that started it exits, including after SIGKILL. Windows needs no helper
/// because a kill-on-close job object does the same.
#[derive(Clone, Debug)]
pub struct ProcessGuard {
    #[cfg(unix)]
    executable: PathBuf,
    #[cfg(unix)]
    arguments: Vec<OsString>,
}

impl ProcessGuard {
    /// `executable` started with `arguments` and then [`PROCESS_GUARD_ARGUMENT`] must pass the
    /// arguments that follow it to [`run_process_guard`].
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

/// A command whose whole process tree is killed when its child is dropped. With a guard, the
/// tree is also killed when this process dies without cleaning up.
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
            .wrap(KillOnDrop);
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
            .wrap(KillOnDrop);
        command
    }
}

#[cfg(unix)]
pub use guard::run_process_guard;

#[cfg(unix)]
mod guard {
    use std::ffi::OsString;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use nix::sys::resource::{Resource, setrlimit};
    use nix::sys::signal::{SigHandler, Signal, raise, signal};

    use crate::parent_watch::Parent;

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

    /// Runs the program from the arguments that follow [`super::PROCESS_GUARD_ARGUMENT`] and
    /// exits the same way it does.
    pub fn run_process_guard(args: impl Iterator<Item = OsString>) -> i32 {
        let request = match Request::parse(args) {
            Ok(request) => request,
            Err(message) => {
                report(&message);
                return 64;
            }
        };
        #[cfg(target_os = "macos")]
        let run_marker = request.run_marker;
        let cleanup = move || {
            #[cfg(target_os = "macos")]
            if let Some(run_marker) = &run_marker {
                let _ = crate::platform::macos::members::terminate_blocking(run_marker);
            }
        };
        if let Err(error) = Parent::from_raw(request.parent).stop_when_it_exits_after(cleanup) {
            report(&format!("unable to watch the parent process: {error}"));
            return 70;
        }
        match std::process::Command::new(&request.program)
            .args(&request.args)
            .status()
        {
            Ok(status) => exit_like(status),
            Err(error) => {
                report(&format!(
                    "unable to start {}: {error}",
                    request.program.display()
                ));
                127
            }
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

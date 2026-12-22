use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use color_eyre::eyre::{Result, WrapErr, ensure};
use kraai_tui::StartupOptions;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

use super::runtime;

pub(crate) const SOURCE: &[u8] = include_bytes!("terminal.rs");
pub(crate) const COMMAND: &str = "terminal";

const ENTER_ALTERNATE_SCREEN: &str = "\x1b[?1049h";
const DRAW_TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: Winsize = Winsize {
    ws_row: 40,
    ws_col: 120,
    ws_xpixel: 0,
    ws_ypixel: 0,
};

pub(crate) struct Terminal {
    controller: File,
    child: Child,
    drawn: Vec<u8>,
    waited: usize,
}

impl Terminal {
    pub(crate) fn spawn(directory: &Path, message: Option<&str>) -> Result<Self> {
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        fcntl_setfd(&controller, FdFlags::CLOEXEC)?;
        grantpt(&controller)?;
        unlockpt(&controller)?;
        let path = ptsname(&controller, Vec::new())?;
        let tty = rustix::fs::open(
            path,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        tcsetwinsize(&tty, SIZE)?;
        let child = Command::new(std::env::current_exe()?)
            .arg(COMMAND)
            .arg(directory)
            .args(message)
            .current_dir(runtime::workspace(directory))
            .env("HOME", directory.join("home"))
            .env("TERM", "xterm-256color")
            .stdin(Stdio::from(tty.try_clone()?))
            .stdout(Stdio::from(tty.try_clone()?))
            .stderr(Stdio::from(tty))
            .spawn()
            .wrap_err("start the TUI in a terminal")?;
        Ok(Self {
            controller: controller.into(),
            child,
            drawn: Vec::new(),
            waited: 0,
        })
    }

    pub(crate) fn wait_until_open(&mut self) -> Result<()> {
        self.wait_for(ENTER_ALTERNATE_SCREEN)
    }

    pub(crate) fn wait_for(&mut self, text: &str) -> Result<()> {
        let started = Instant::now();
        let mut buffer = [0; 16 * 1024];
        let mut searched = self.waited;
        loop {
            if let Some(start) = self
                .drawn_since(searched)
                .windows(text.len())
                .position(|window| window == text.as_bytes())
            {
                self.waited = searched + start + text.len();
                return Ok(());
            }
            searched = searched.max((self.drawn.len() + 1).saturating_sub(text.len()));
            let remaining = Timespec::try_from(DRAW_TIMEOUT.saturating_sub(started.elapsed()))?;
            let mut readable = [PollFd::new(&self.controller, PollFlags::IN)];
            ensure!(
                poll(&mut readable, Some(&remaining))? > 0,
                "The TUI did not draw {text:?} in time"
            );
            let read = self
                .controller
                .read(&mut buffer)
                .wrap_err("read the terminal")?;
            ensure!(read > 0, "The TUI closed its terminal");
            self.drawn
                .extend_from_slice(buffer.get(..read).unwrap_or_default());
        }
    }

    pub(crate) fn waited(&self) -> usize {
        self.waited
    }

    pub(crate) fn drawn_since(&self, start: usize) -> &[u8] {
        self.drawn.get(start..).unwrap_or_default()
    }

    pub(crate) fn type_and_wait(&mut self, key: char) -> Result<()> {
        let mut encoded = [0; 4];
        let encoded = key.encode_utf8(&mut encoded);
        self.controller.write_all(encoded.as_bytes())?;
        self.wait_for(encoded)
    }

    pub(crate) fn kill(&mut self) -> Result<()> {
        self.child.kill()?;
        self.child.wait()?;
        Ok(())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

pub(crate) fn run(directory: &Path, message: Option<String>) -> Result<()> {
    nix::unistd::setsid()?;
    rustix::process::ioctl_tiocsctty(std::io::stdin())?;
    let builder = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(runtime::builder(directory))?;
    kraai_tui::run(
        builder,
        StartupOptions {
            agent_profile_id: Some(runtime::PROFILE.into()),
            message,
        },
    )
}

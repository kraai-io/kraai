use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use color_eyre::eyre::{Result, WrapErr, ensure};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags};
use rustix::io::{Errno, FdFlags, fcntl_setfd};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

use super::runtime;

const ENTER_ALTERNATE_SCREEN: &str = "\x1b[?1049h";
const DRAW_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const COLUMNS: u16 = 120;
pub(crate) const FIRST_KEY: char = 'Ā';
const SIZE: Winsize = Winsize {
    ws_row: 40,
    ws_col: COLUMNS,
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
        let child = Command::new(runtime::PROGRAM)
            .arg(kraai_perf::TERMINAL_COMMAND)
            .arg(directory)
            .args(message)
            .current_dir(runtime::workspace(directory))
            .env("HOME", kraai_perf::home(directory))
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
            let remaining = DRAW_TIMEOUT.saturating_sub(started.elapsed());
            ensure!(
                !remaining.is_zero(),
                "The TUI did not draw {text:?} in time"
            );
            let mut readable = [PollFd::new(&self.controller, PollFlags::IN)];
            match poll(&mut readable, Some(&Timespec::try_from(remaining)?)) {
                Ok(0) | Err(Errno::INTR) => continue,
                ready => ready?,
            };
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

    pub(crate) fn press(&mut self, keys: &str) -> Result<()> {
        Ok(self.controller.write_all(keys.as_bytes())?)
    }

    pub(crate) fn type_and_wait(&mut self, key: char) -> Result<()> {
        self.press_and_type("", key)
    }

    /// The composer is drawn below the chat, so once `key` shows, whatever `keys` did to the chat
    /// is on screen too.
    pub(crate) fn press_and_type(&mut self, keys: &str, key: char) -> Result<()> {
        self.press(&format!("{keys}{key}"))?;
        self.wait_for(key.encode_utf8(&mut [0; 4]))
    }

    pub(crate) fn resize(&self, columns: u16) -> Result<()> {
        Ok(tcsetwinsize(
            &self.controller,
            Winsize {
                ws_col: columns,
                ..SIZE
            },
        )?)
    }

    pub(crate) fn terminate(&mut self) -> Result<()> {
        kill_process(Pid::from_child(&self.child), Signal::TERM)?;
        self.child.wait()?;
        Ok(())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

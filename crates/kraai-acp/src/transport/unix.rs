use std::io;
use std::os::fd::{AsFd, OwnedFd};

use futures::future::Either;
use rustix::fs::{FileType, OFlags, fcntl_getfl, fcntl_setfl, fstat};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

type Endpoint<T, P> = (Either<P, blocking::Unblock<T>>, Option<RestoreFlags<T>>);

pub(super) fn input<T: AsFd>(stream: T) -> io::Result<Endpoint<T, Compat<Receiver>>> {
    open(stream, |fd| Ok(Receiver::from_owned_fd(fd)?.compat()))
}

pub(super) fn output<T: AsFd>(stream: T) -> io::Result<Endpoint<T, Compat<Sender>>> {
    open(stream, |fd| Ok(Sender::from_owned_fd(fd)?.compat_write()))
}

fn open<T: AsFd, P>(
    stream: T,
    register: impl FnOnce(OwnedFd) -> io::Result<P>,
) -> io::Result<Endpoint<T, P>> {
    if FileType::from_raw_mode(fstat(&stream)?.st_mode) != FileType::Fifo {
        return Ok((Either::Right(super::unblock(stream)), None));
    }
    let fd = stream.as_fd().try_clone_to_owned()?;
    let flags = fcntl_getfl(&stream)?;
    let restore = RestoreFlags { stream, flags };
    Ok((Either::Left(register(fd)?), Some(restore)))
}

pub(super) struct RestoreFlags<T: AsFd> {
    stream: T,
    flags: OFlags,
}

impl<T: AsFd> Drop for RestoreFlags<T> {
    fn drop(&mut self) {
        if !self.flags.contains(OFlags::NONBLOCK)
            && let Err(error) = rustix::io::retry_on_intr(|| fcntl_setfl(&self.stream, self.flags))
        {
            tracing::warn!(%error, "Failed to restore ACP pipe flags");
        }
    }
}

#[cfg(test)]
mod tests;

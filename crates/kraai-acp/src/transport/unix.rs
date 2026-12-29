use std::io;
use std::os::fd::{AsFd, OwnedFd};

use futures::future::Either;
use rustix::fs::{FileType, OFlags, fcntl_getfl, fcntl_setfl, fstat};
use rustix::net::{AddressFamily, SocketType, getpeername, getsockname, sockopt::socket_type};
use tokio::net::UnixStream;
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio_util::compat::{Compat, TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

type Endpoint<T, P> = (
    Either<Either<P, Compat<UnixStream>>, blocking::Unblock<T>>,
    Option<RestoreFlags<T>>,
);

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
    let kind = FileType::from_raw_mode(fstat(&stream)?.st_mode);
    let socket = kind == FileType::Socket
        && socket_type(&stream)? == SocketType::STREAM
        && getsockname(&stream)?.address_family() == AddressFamily::UNIX
        && getpeername(&stream).is_ok();
    if !socket && kind != FileType::Fifo {
        return Ok((Either::Right(super::unblock(stream)), None));
    }
    let fd = stream.as_fd().try_clone_to_owned()?;
    let flags = fcntl_getfl(&stream)?;
    let restore = RestoreFlags { stream, flags };
    let endpoint = if socket {
        let stream = std::os::unix::net::UnixStream::from(fd);
        stream.set_nonblocking(true)?;
        Either::Right(UnixStream::from_std(stream)?.compat())
    } else {
        Either::Left(register(fd)?)
    };
    Ok((Either::Left(endpoint), Some(restore)))
}

pub(super) struct RestoreFlags<T: AsFd> {
    stream: T,
    flags: OFlags,
}

impl<T: AsFd> Drop for RestoreFlags<T> {
    fn drop(&mut self) {
        if !self.flags.contains(OFlags::NONBLOCK)
            && let Err(error) = rustix::io::retry_on_intr(|| {
                let flags = fcntl_getfl(&self.stream)?;
                fcntl_setfl(&self.stream, flags - OFlags::NONBLOCK)
            })
        {
            tracing::warn!(%error, "Failed to restore ACP descriptor flags");
        }
    }
}

#[cfg(test)]
mod tests;

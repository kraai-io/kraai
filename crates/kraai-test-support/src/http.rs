//! T3 Code's preview port scanner sends `GET /` to every port a T3 thread's process listens on,
//! so fixtures serve their test's traffic under a path and answer everything else with 404.

use std::io::{self, Read};
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

pub const PATH: &str = "/kraai-fixture";

const MAX_REQUEST_LINE: usize = 8192;
const NOT_FOUND: &[u8] =
    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

pub struct Listener {
    inner: TcpListener,
    prefix: String,
    pending: JoinSet<Option<(TcpStream, SocketAddr)>>,
}

impl Listener {
    pub async fn bind(prefix: &str) -> io::Result<Self> {
        let inner = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        Ok(Self::from_listener(inner, prefix))
    }

    pub fn from_listener(inner: TcpListener, prefix: &str) -> Self {
        Self {
            inner,
            prefix: prefix.to_owned(),
            pending: JoinSet::new(),
        }
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    pub fn url(&self) -> io::Result<String> {
        Ok(format!("http://{}{}", self.local_addr()?, self.prefix))
    }

    pub async fn accept(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
        loop {
            tokio::select! {
                accepted = self.inner.accept() => {
                    let (stream, address) = accepted?;
                    let prefix = self.prefix.clone();
                    self.pending.spawn(async move {
                        expected(stream, &prefix).await.map(|stream| (stream, address))
                    });
                }
                Some(finished) = self.pending.join_next() => {
                    if let Ok(Some(accepted)) = finished {
                        return Ok(accepted);
                    }
                }
            }
        }
    }
}

async fn expected(mut stream: TcpStream, prefix: &str) -> Option<TcpStream> {
    let mut line = vec![0; MAX_REQUEST_LINE];
    let mut peeked = 0;
    loop {
        let read = stream.peek(&mut line).await.ok()?;
        if let Some(end) = line_end(line.get(..read)?) {
            if targets(line.get(..end)?, prefix) {
                return Some(stream);
            }
            break;
        }
        if read == 0 || read == line.len() {
            break;
        }
        if read == peeked {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        peeked = read;
    }
    let _ = stream.write_all(NOT_FOUND).await;
    let _ = stream.shutdown().await;
    let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
    None
}

pub fn received(listener: &std::net::TcpListener, prefix: &str) -> io::Result<bool> {
    loop {
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(error),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        let mut line = Vec::new();
        let mut chunk = [0; 1024];
        while line.len() < MAX_REQUEST_LINE && line_end(&line).is_none() {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => line.extend_from_slice(chunk.get(..read).unwrap_or_default()),
            }
        }
        if line_end(&line)
            .and_then(|end| line.get(..end))
            .is_some_and(|line| targets(line, prefix))
        {
            return Ok(true);
        }
    }
}

/// Answers one request per scripted `(status, body)` pair and returns the raw requests it read.
pub async fn scripted(
    prefix: &str,
    responses: Vec<(&'static str, String)>,
) -> io::Result<(String, JoinHandle<io::Result<Vec<String>>>)> {
    let mut listener = Listener::bind(prefix).await?;
    let url = listener.url()?;
    let task = tokio::spawn(async move {
        crate::hang_guard(async move {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().await?;
                requests.push(read_request(&mut stream).await?);
                let content_type = if body.starts_with("data:") {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await?;
            }
            Ok(requests)
        })
        .await
        .map_err(io::Error::other)?
    });
    Ok((url, task))
}

pub async fn read_request(stream: &mut TcpStream) -> io::Result<String> {
    let mut bytes = Vec::new();
    loop {
        let mut buffer = [0_u8; 4096];
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "request ended early",
            ));
        }
        bytes.extend_from_slice(buffer.get(..read).unwrap_or_default());
        if let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(bytes.get(..header_end).unwrap_or_default());
            let content_length = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map(|(_, value)| value.trim().parse::<usize>())
                .transpose()
                .map_err(io::Error::other)?
                .unwrap_or_default();
            if bytes.len() >= header_end + 4 + content_length {
                break;
            }
        }
    }
    String::from_utf8(bytes).map_err(io::Error::other)
}

fn line_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(2).position(|pair| pair == b"\r\n")
}

fn targets(request_line: &[u8], prefix: &str) -> bool {
    request_line
        .split(|byte| *byte == b' ')
        .nth(1)
        .is_some_and(|target| target.starts_with(prefix.as_bytes()))
}

#[cfg(test)]
mod tests;

use std::time::Duration;

use color_eyre::eyre::Result;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use super::forwarding::write_error;
use super::request::RequestHead;

pub(super) const CATALOG_AUTHORITY: &str = "models.dev:443";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(test)]
mod tests;

pub(super) async fn open<Stream>(
    mut stream: Stream,
    head: RequestHead,
    upstream: &str,
) -> Result<()>
where
    Stream: AsyncRead + AsyncWrite + Unpin,
{
    if head.request.target != CATALOG_AUTHORITY {
        write_error(&mut stream, 403, "Forbidden").await?;
        return Ok(());
    }
    let Ok(Ok(mut upstream)) =
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(upstream)).await
    else {
        write_error(&mut stream, 502, "Bad Gateway").await?;
        return Ok(());
    };
    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;
    upstream.write_all(&head.into_buffered()).await?;
    let _ = tokio::time::timeout(
        TUNNEL_TIMEOUT,
        tokio::io::copy_bidirectional(&mut stream, &mut upstream),
    )
    .await;
    Ok(())
}

use crate::preview::mux;
pub use crate::preview::{Link, Stream};
use std::{future::poll_fn, io, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::compat::FuturesAsyncReadCompatExt;
use yamux::Mode;

pub const LIMIT: usize = 64;
pub const PORT: &str = "org.hoot.outbound.0";
pub const PROXY: &str = "http://127.0.0.1:18080";

const READY: u8 = 1;

pub async fn handshake(io: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> io::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        io.write_u8(READY).await?;
        if io.read_u8().await? != READY {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    })
    .await?
}

pub async fn serve_ready(
    io: impl AsyncRead + AsyncWrite + Unpin,
    mut accept: impl FnMut(Stream),
) -> io::Result<()> {
    let mut conn = mux(io, Mode::Server, LIMIT);
    while let Some(stream) = poll_fn(|cx| conn.poll_next_inbound(cx)).await {
        accept(stream.map_err(io::Error::other)?.compat());
    }
    Ok(())
}

pub async fn guest(
    mut io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
) -> io::Result<Link> {
    if io.read_u8().await? != READY {
        return Err(io::ErrorKind::InvalidData.into());
    }
    io.write_u8(READY).await?;
    Ok(Link::from_io(io, LIMIT))
}

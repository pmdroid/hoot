//! One registration per private virtio port connection. Subsequent streams
//! carry bytes only. Neither HTTP headers nor stream data can select a target.
use crate::{MAX_ID_LEN, OperationId};
use std::{future::poll_fn, io, task::Poll};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, oneshot},
};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use yamux::{Config, Connection, Mode};

pub const PORT: &str = "org.hoot.preview.0";
pub const LIMIT: usize = 8;
/// The longest a preview runs. The guest daemon stops the server after it too,
/// so a change here needs a new guest image.
pub const LIFETIME: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
pub type Stream = Compat<yamux::Stream>;

pub(crate) fn mux<T: AsyncRead + AsyncWrite + Unpin>(
    io: T,
    mode: Mode,
    streams: usize,
) -> Connection<Compat<T>> {
    let mut config = Config::default();
    config
        .set_max_num_streams(streams)
        .set_max_connection_receive_window(Some(streams * 512 * 1024))
        .set_read_after_close(false);
    Connection::new(io.compat(), config, mode)
}

pub struct Link(mpsc::Sender<oneshot::Sender<Stream>>);

impl Link {
    pub async fn connect<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        mut io: T,
        op: &OperationId,
        port: u16,
    ) -> io::Result<Self> {
        io.write_u16(port).await?;
        io.write_u8(op.as_str().len() as u8).await?;
        io.write_all(op.as_str().as_bytes()).await?;
        if io.read_u8().await? != 1 {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        Ok(Self::from_io(io, LIMIT))
    }

    pub(crate) fn from_io(
        io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        streams: usize,
    ) -> Self {
        let mut conn = mux(io, Mode::Client, streams);
        let (tx, mut rx) = mpsc::channel::<oneshot::Sender<Stream>>(streams);
        tokio::spawn(async move {
            // Always drive the connection, including when all streams are
            // waiting for replies. Guest-initiated streams are forbidden.
            poll_fn(|cx| {
                if conn.poll_next_inbound(cx).is_ready() {
                    return Poll::Ready(());
                }
                match rx.poll_recv(cx) {
                    Poll::Ready(Some(reply)) => {
                        let Poll::Ready(Ok(stream)) = conn.poll_new_outbound(cx) else {
                            return Poll::Ready(());
                        };
                        let _ = reply.send(stream.compat());
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                    Poll::Ready(None) => Poll::Ready(()),
                    Poll::Pending => Poll::Pending,
                }
            })
            .await
        });
        Self(tx)
    }
    pub async fn open(&self) -> io::Result<Stream> {
        let (tx, rx) = oneshot::channel();
        self.0
            .try_send(tx)
            .map_err(|_| io::ErrorKind::NotConnected)?;
        rx.await.map_err(|_| io::ErrorKind::NotConnected.into())
    }
    pub async fn closed(&self) {
        self.0.closed().await
    }
}

pub async fn registration(io: &mut (impl AsyncRead + Unpin)) -> io::Result<(OperationId, u16)> {
    let port = io.read_u16().await?;
    let len = io.read_u8().await? as usize;
    if port < 1024 || len > MAX_ID_LEN {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut id = vec![0; len];
    io.read_exact(&mut id).await?;
    let op = OperationId::new(String::from_utf8(id).map_err(|_| io::ErrorKind::InvalidData)?)
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    Ok((op, port))
}

pub async fn serve<T: AsyncRead + AsyncWrite + Unpin>(
    mut io: T,
    current: impl Fn() -> bool,
    mut accept: impl FnMut(Stream) -> bool,
) -> io::Result<()> {
    io.write_u8(1).await?;
    let mut conn = mux(io, Mode::Server, LIMIT);
    // Dropping a virtio descriptor does not close QEMU's Unix socket.
    // Send GoAway explicitly when the registered listener goes away.
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tokio::select! {
            _=tick.tick()=>if !current(){break},
            next=poll_fn(|cx|conn.poll_next_inbound(cx))=>{
                let Some(Ok(stream))=next else{return Ok(())};
                if !current() || !accept(stream.compat()){break}
            }
        }
    }
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        poll_fn(|cx| conn.poll_close(cx)),
    )
    .await;
    Ok(())
}

//! The virtio-serial character device as an async byte stream.
//!
//! A virtio console port can be open only once, so reads and writes share one
//! non-blocking descriptor driven by Tokio's reactor.

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// A non-blocking descriptor that implements `AsyncRead` and `AsyncWrite`.
pub struct FdStream {
    inner: AsyncFd<OwnedFd>,
}

impl FdStream {
    /// Wraps a descriptor and switches it to non-blocking mode.
    pub fn new(fd: OwnedFd) -> io::Result<Self> {
        let raw = fd.as_raw_fd();
        // SAFETY: fcntl on a descriptor this function owns.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        if unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the OwnedFd is moved into the AsyncFd and stays open, on the
        // same descriptor, until the AsyncFd is dropped.
        let inner = unsafe { AsyncFd::register(fd) }.map_err(io::Error::from)?;
        Ok(Self { inner })
    }
}

impl AsyncRead for FdStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let mut guard = ready!(self.inner.poll_read_ready(cx))?;
            let unfilled = buf.initialize_unfilled();
            let result = guard.try_io(|inner| {
                // SAFETY: reads into a buffer of the given length.
                let read = unsafe {
                    libc::read(
                        inner.as_raw_fd(),
                        unfilled.as_mut_ptr().cast(),
                        unfilled.len(),
                    )
                };
                if read < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(read as usize)
                }
            });
            match result {
                Ok(Ok(read)) => {
                    buf.advance(read);
                    return Poll::Ready(Ok(()));
                }
                Ok(Err(error)) => return Poll::Ready(Err(error)),
                Err(_would_block) => continue,
            }
        }
    }
}

impl AsyncWrite for FdStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            let mut guard = ready!(self.inner.poll_write_ready(cx))?;
            let result = guard.try_io(|inner| {
                // SAFETY: writes from a buffer of the given length.
                let written =
                    unsafe { libc::write(inner.as_raw_fd(), buf.as_ptr().cast(), buf.len()) };
                if written < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(written as usize)
                }
            });
            match result {
                Ok(result) => return Poll::Ready(result),
                Err(_would_block) => continue,
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Refuses a control device that anyone but root can open. Workloads run as
/// an unprivileged user, so a root-owned device with mode 0600 keeps them out.
pub fn check_device_permissions(metadata: &Metadata) -> Result<(), String> {
    if metadata.uid() != 0 {
        return Err(format!(
            "the control device is owned by uid {}, not root",
            metadata.uid()
        ));
    }
    let mode = metadata.mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "the control device has mode {mode:o}; only its owner may open it"
        ));
    }
    Ok(())
}

/// Opens the control device for reading and writing. The descriptor is
/// close-on-exec, so commands never inherit it. Keep the returned file open
/// for the daemon's whole life and give each session a duplicate: while the
/// port stays open, data the host sends between sessions waits for the next
/// one instead of being dropped.
pub fn open_device(path: &Path, check_permissions: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if check_permissions {
        check_device_permissions(&file.metadata()?)
            .map_err(|why| io::Error::new(io::ErrorKind::PermissionDenied, why))?;
    }
    Ok(file)
}

/// A stream for one session over a duplicate of the device's descriptor.
pub fn session_stream(device: &File) -> io::Result<FdStream> {
    FdStream::new(OwnedFd::from(device.try_clone()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn fd_stream_reads_and_writes() {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut stream = FdStream::new(OwnedFd::from(ours)).unwrap();
        theirs.set_nonblocking(true).unwrap();
        let mut theirs = tokio::net::UnixStream::from_std(theirs).unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        theirs.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");
        theirs.write_all(b"pong").await.unwrap();
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"pong");
        drop(theirs);
        assert_eq!(stream.read(&mut buf).await.unwrap(), 0);
    }

    #[test]
    fn group_or_world_access_is_refused() {
        let dir = std::env::temp_dir().join(format!("guestd-perm-{}", uuid::Uuid::new_v4()));
        std::fs::write(&dir, b"").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o666)).unwrap();
        let error = check_device_permissions(&std::fs::metadata(&dir).unwrap()).unwrap_err();
        // Run as root the mode is the reason, otherwise the owner is.
        assert!(error.contains("mode 666") || error.contains("not root"));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o600)).unwrap();
        let result = check_device_permissions(&std::fs::metadata(&dir).unwrap());
        // SAFETY: getuid has no preconditions.
        if unsafe { libc::getuid() } == 0 {
            assert!(result.is_ok());
        } else {
            assert!(result.unwrap_err().contains("not root"));
        }
        std::fs::remove_file(&dir).unwrap();
    }
}

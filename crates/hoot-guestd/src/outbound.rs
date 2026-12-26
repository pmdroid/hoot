use hoot_guestd::device;
use hoot_sandbox_protocol::outbound;
use std::{io, path::PathBuf, time::Duration};
use tokio::{net::TcpListener, task::JoinSet};

pub async fn start() {
    let path = PathBuf::from(format!("/dev/virtio-ports/{}", outbound::PORT));
    let Ok(file) = device::open_device(&path, true) else {
        return;
    };
    let Ok(listener) = TcpListener::bind(outbound::PROXY.trim_start_matches("http://")).await
    else {
        return;
    };
    tokio::spawn(async move {
        while let Ok(stream) = device::session_stream(&file) {
            match outbound::guest(stream).await {
                Ok(link) => {
                    let _ = forward(listener, link).await;
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(_) => break,
            }
        }
    });
}

async fn forward(listener: TcpListener, link: outbound::Link) -> io::Result<()> {
    let mut active = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = link.closed() => return Ok(()),
            _ = active.join_next(), if !active.is_empty() => {},
            client = listener.accept(), if active.len() < outbound::LIMIT => {
                let (mut socket, _) = client?;
                let mut tunnel = link.open().await?;
                active.spawn(async move {
                    if let Ok(Ok(1)) = tokio::time::timeout(Duration::from_secs(15), socket.peek(&mut [0])).await {
                        let _ = tokio::io::copy_bidirectional(&mut socket, &mut tunnel).await;
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, duplex},
        net::TcpStream,
        sync::mpsc,
        time::timeout,
    };

    #[tokio::test]
    async fn separate_tunnels_are_bounded_and_close_with_the_host() {
        timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (mut host, device) = duplex(4096);
            let (tx, mut accepted) = mpsc::channel(outbound::LIMIT);
            let host = tokio::spawn(async move {
                outbound::handshake(&mut host).await.unwrap();
                outbound::serve_ready(host, |stream| tx.try_send(stream).unwrap()).await
            });
            let guest = tokio::spawn(forward(listener, outbound::guest(device).await.unwrap()));
            const REQUEST: &[u8] = b"CONNECT example.org:443 HTTP/1.1\r\n\r\n";
            let mut clients = Vec::new();
            let mut tunnels = Vec::new();
            for i in 0..outbound::LIMIT {
                let mut client = TcpStream::connect(address).await.unwrap();
                client.write_all(REQUEST).await.unwrap();
                let mut tunnel = accepted.recv().await.unwrap();
                let mut bytes = [0; REQUEST.len()];
                tunnel.read_exact(&mut bytes).await.unwrap();
                assert_eq!(bytes.as_slice(), REQUEST);
                tunnel.write_u8(i as u8).await.unwrap();
                clients.push(client);
                tunnels.push(tunnel);
            }
            for (i, client) in clients.iter_mut().enumerate() {
                assert_eq!(client.read_u8().await.unwrap(), i as u8);
            }
            let mut waiting = TcpStream::connect(address).await.unwrap();
            waiting.write_all(REQUEST).await.unwrap();
            assert!(
                timeout(Duration::from_millis(80), accepted.recv())
                    .await
                    .is_err()
            );
            clients.pop().unwrap().shutdown().await.unwrap();
            tunnels.pop().unwrap().shutdown().await.unwrap();
            let mut next = accepted.recv().await.unwrap();
            assert_eq!(next.read_u8().await.unwrap(), b'C');
            host.abort();
            guest.await.unwrap().unwrap();
            assert!(TcpStream::connect(address).await.is_err());
            for mut client in clients {
                assert!(client.read_u8().await.is_err());
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn neither_endpoint_accepts_an_unknown_handshake() {
        let (mut host, device) = duplex(16);
        host.write_u8(0).await.unwrap();
        assert!(outbound::guest(device).await.is_err());
        let (mut host, mut device) = duplex(16);
        device.write_u8(0).await.unwrap();
        assert!(outbound::handshake(&mut host).await.is_err());
    }
}

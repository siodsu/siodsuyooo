//! Local SOCKS5 inbound that forwards every connection through a node using
//! the embedded outbound core. Runs as ordinary tasks on the daemon's (compact)
//! tokio runtime — no child process, no `shoes.exe`.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::model::Node;
use crate::shoes_core::{outbound, socks5};

/// Cumulative byte counters of a [`LocalProxy`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrafficSnapshot {
    /// Bytes uploaded: client -> remote node.
    pub tx_bytes: u64,
    /// Bytes downloaded: remote node -> client.
    pub rx_bytes: u64,
}

/// A running local SOCKS5 proxy bound to `127.0.0.1:<port>`.
pub struct LocalProxy {
    pub local_addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    join: JoinHandle<()>,
    tx: Arc<AtomicU64>,
    rx: Arc<AtomicU64>,
}

impl LocalProxy {
    /// Starts a local SOCKS5 listener that forwards through `node`.
    pub async fn start(node: Node) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local_addr = listener.local_addr()?;
        let (shutdown, shutdown_rx) = watch::channel(false);
        let tx = Arc::new(AtomicU64::new(0));
        let rx = Arc::new(AtomicU64::new(0));
        let node = Arc::new(node);
        let join = tokio::spawn(serve(
            listener,
            node,
            shutdown_rx,
            Arc::clone(&tx),
            Arc::clone(&rx),
        ));
        Ok(Self {
            local_addr,
            shutdown,
            join,
            tx,
            rx,
        })
    }

    /// Cumulative traffic counters (TX = uploaded, RX = downloaded).
    pub fn traffic(&self) -> TrafficSnapshot {
        TrafficSnapshot {
            tx_bytes: self.tx.load(Ordering::Relaxed),
            rx_bytes: self.rx.load(Ordering::Relaxed),
        }
    }

    /// Signals the accept loop to stop.
    pub fn shutdown(&self) {
        let _ = self.shutdown.send(true);
    }

    /// Whether the background accept loop has finished.
    pub fn is_finished(&self) -> bool {
        self.join.is_finished()
    }
}

async fn serve(
    listener: TcpListener,
    node: Arc<Node>,
    mut shutdown_rx: watch::Receiver<bool>,
    tx: Arc<AtomicU64>,
    rx: Arc<AtomicU64>,
) {
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => break,
            accepted = listener.accept() => match accepted {
                Ok((mut stream, _)) => {
                    let node = Arc::clone(&node);
                    let tx = Arc::clone(&tx);
                    let rx = Arc::clone(&rx);
                    tokio::spawn(async move {
                        let _ = handle_connection(&mut stream, &node, tx, rx).await;
                    });
                }
                Err(_) => continue,
            }
        }
    }
}

async fn handle_connection(
    stream: &mut TcpStream,
    node: &Node,
    tx: Arc<AtomicU64>,
    rx: Arc<AtomicU64>,
) -> io::Result<()> {
    let target = socks5::accept(stream).await?;
    let remote = outbound::connect_node(node, &target)
        .await
        .map_err(io::Error::other)?;

    let (mut client_read, mut client_write) = tokio::io::split(stream);
    let (mut remote_read, mut remote_write) = tokio::io::split(remote);
    let upload = pipe_counted(&mut client_read, &mut remote_write, tx);
    let download = pipe_counted(&mut remote_read, &mut client_write, rx);
    // Either direction closing is enough to tear the tunnel down.
    let _ = tokio::try_join!(upload, download);
    Ok(())
}

/// Copies `reader` to `writer`, counting every byte read in `counter`.
async fn pipe_counted<R, W>(reader: &mut R, writer: &mut W, counter: Arc<AtomicU64>) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            let _ = writer.shutdown().await;
            return Ok(());
        }
        counter.fetch_add(read as u64, Ordering::Relaxed);
        writer.write_all(&buffer[..read]).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::model::{Protocol, Security, TransportOptions};

    /// A fake SOCKS5 server that echoes everything after the handshake, so the
    /// LocalProxy has a real node to forward through.
    async fn echo_socks5_server(listener: TcpListener) {
        let (mut stream, _) = listener.accept().await.unwrap();
        // Greeting.
        let mut greeting = [0u8; 3];
        stream.read_exact(&mut greeting).await.unwrap();
        stream.write_all(&[0x05, 0x00]).await.unwrap();

        // CONNECT request: header + address + port.
        let mut head = [0u8; 4];
        stream.read_exact(&mut head).await.unwrap();
        match head[3] {
            0x01 => {
                let mut b = [0u8; 4];
                stream.read_exact(&mut b).await.unwrap();
            }
            0x03 => {
                let mut len = [0u8; 1];
                stream.read_exact(&mut len).await.unwrap();
                let mut host = vec![0u8; len[0] as usize];
                stream.read_exact(&mut host).await.unwrap();
            }
            0x04 => {
                let mut b = [0u8; 16];
                stream.read_exact(&mut b).await.unwrap();
            }
            _ => {}
        }
        let mut port = [0u8; 2];
        stream.read_exact(&mut port).await.unwrap();

        stream
            .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();

        // Echo.
        let mut buf = [0u8; 4096];
        loop {
            let n = match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if stream.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
    }

    #[tokio::test]
    async fn local_proxy_forwards_through_a_socks5_node() {
        // The upstream "node" is a fake SOCKS5 echo server.
        let node_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_addr = node_listener.local_addr().unwrap();
        tokio::spawn(echo_socks5_server(node_listener));

        let node = Node {
            id: 1,
            name: "fake".into(),
            protocol: Protocol::Socks {
                username: None,
                password: None,
            },
            server: "127.0.0.1".into(),
            port: node_addr.port(),
            security: Security::None,
            transport: TransportOptions::Tcp,
            fingerprint: None,
            source: None,
        };

        let proxy = LocalProxy::start(node).await.unwrap();
        let proxy_addr = proxy.local_addr;

        // Client connects to the local SOCKS5 proxy and requests a target.
        let mut client = TcpStream::connect(proxy_addr).await.unwrap();
        client.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut sel = [0u8; 2];
        client.read_exact(&mut sel).await.unwrap();
        assert_eq!(sel, [0x05, 0x00]);
        // CONNECT to example.com:443 (ATYP 0x03 = domain name).
        let mut req = vec![0x05, 0x01, 0x00, 0x03, 11];
        req.extend_from_slice(b"example.com");
        req.extend_from_slice(&443u16.to_be_bytes());
        client.write_all(&req).await.unwrap();
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[1], 0x00);

        client.write_all(b"through the tunnel").await.unwrap();
        let mut out = vec![0u8; 18];
        client.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"through the tunnel");

        let traffic = proxy.traffic();
        assert_eq!(traffic.tx_bytes, 18);
        assert_eq!(traffic.rx_bytes, 18);

        proxy.shutdown();
        proxy.join.await.unwrap();
    }
}

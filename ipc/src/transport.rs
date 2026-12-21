//! Async IPC transport.
//!
//! | Platform          | Transport                          |
//! |-------------------|------------------------------------|
//! | Linux/Android/iOS | Unix domain socket (`AF_UNIX`)     |
//! | Windows           | Named pipe (`\\.\pipe\<name>`)     |
//!
//! Both transports expose the same [`IpcStream`] type, which implements
//! [`AsyncRead`] + [`AsyncWrite`] and feeds [`crate::frame::FrameCodec`].

use std::time::Duration;

use crate::endpoint::Endpoint;
use crate::error::{IpcError, IpcResult};

/// Default number of retries when the daemon is still starting up.
pub const DEFAULT_CONNECT_RETRIES: u32 = 20;
/// Default delay between connection attempts.
pub const DEFAULT_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(50);

#[cfg(not(any(unix, windows)))]
compile_error!("the `ipc` crate supports Unix domain sockets (unix) and Windows named pipes only");

// ---------------------------------------------------------------------------
// Unix domain sockets (Linux, Android, iOS, macOS, BSD)
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod platform {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use tokio::net::{UnixListener, UnixStream};

    use crate::endpoint::Endpoint;
    use crate::error::{IpcError, IpcResult};

    /// Cross-platform stream handle backed by a Unix domain socket.
    pub struct IpcStream {
        inner: UnixStream,
    }

    impl IpcStream {
        pub(crate) fn new(inner: UnixStream) -> Self {
            Self { inner }
        }

        /// Borrows the underlying socket.
        pub fn unix_stream(&self) -> &UnixStream {
            &self.inner
        }
    }

    impl AsyncRead for IpcStream {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            Pin::new(&mut this.inner).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for IpcStream {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            Pin::new(&mut this.inner).poll_write(cx, buf)
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            Pin::new(&mut this.inner).poll_flush(cx)
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            Pin::new(&mut this.inner).poll_shutdown(cx)
        }
    }

    /// Listening Unix domain socket; removes its socket file on drop.
    pub struct IpcListener {
        listener: UnixListener,
        path: PathBuf,
    }

    impl IpcListener {
        pub async fn bind(endpoint: &Endpoint) -> IpcResult<Self> {
            let path = endpoint
                .unix_path()
                .ok_or(IpcError::UnsupportedEndpoint)?
                .to_path_buf();

            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    tokio::fs::create_dir_all(parent).await?;
                }
            }
            prepare_socket_path(&path)?;

            let listener = UnixListener::bind(&path)?;
            restrict_socket_permissions(&path)?;

            Ok(Self {
                listener,
                path,
            })
        }

        pub async fn accept(&mut self) -> IpcResult<IpcStream> {
            loop {
                match self.listener.accept().await {
                    Ok((stream, _peer)) => return Ok(IpcStream::new(stream)),
                    // A client may abort between SYN and accept(); never spin
                    // down the daemon because of one failed client.
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted
                                | io::ErrorKind::ConnectionAborted
                                | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue;
                    }
                    Err(error) => return Err(IpcError::Io(error)),
                }
            }
        }

        /// Path of the bound socket file.
        pub fn local_path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for IpcListener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub async fn connect(endpoint: &Endpoint) -> IpcResult<IpcStream> {
        let path = endpoint.unix_path().ok_or(IpcError::UnsupportedEndpoint)?;
        let stream = UnixStream::connect(path).await?;
        Ok(IpcStream::new(stream))
    }

    /// Removes a stale socket left behind by a crashed daemon, and refuses to
    /// steal the path when another daemon is still serving it.
    fn prepare_socket_path(path: &Path) -> io::Result<()> {
        use std::os::unix::fs::FileTypeExt;

        match std::fs::symlink_metadata(path) {
            Ok(metadata) => {
                if !metadata.file_type().is_socket() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} exists and is not a Unix socket", path.display()),
                    ));
                }
                match std::os::unix::net::UnixStream::connect(path) {
                    Ok(_live) => Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!(
                            "another daemon is already listening on {}",
                            path.display()
                        ),
                    )),
                    Err(_stale) => std::fs::remove_file(path),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Only the owning user may connect to the control socket.
    fn restrict_socket_permissions(path: &Path) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
}

// ---------------------------------------------------------------------------
// Windows named pipes
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};

    use crate::endpoint::Endpoint;
    use crate::error::{IpcError, IpcResult};

    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_NO_DATA: i32 = 232;

    /// Cross-platform stream handle backed by a Windows named pipe.
    pub enum IpcStream {
        Server(NamedPipeServer),
        Client(NamedPipeClient),
    }

    impl AsyncRead for IpcStream {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match self.get_mut() {
                IpcStream::Server(server) => Pin::new(server).poll_read(cx, buf),
                IpcStream::Client(client) => Pin::new(client).poll_read(cx, buf),
            }
        }
    }

    impl AsyncWrite for IpcStream {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            match self.get_mut() {
                IpcStream::Server(server) => Pin::new(server).poll_write(cx, buf),
                IpcStream::Client(client) => Pin::new(client).poll_write(cx, buf),
            }
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match self.get_mut() {
                IpcStream::Server(server) => Pin::new(server).poll_flush(cx),
                IpcStream::Client(client) => Pin::new(client).poll_flush(cx),
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match self.get_mut() {
                IpcStream::Server(server) => Pin::new(server).poll_shutdown(cx),
                IpcStream::Client(client) => Pin::new(client).poll_shutdown(cx),
            }
        }
    }

    struct PipeState {
        path: String,
        pending: Option<NamedPipeServer>,
        first: bool,
    }

    impl PipeState {
        fn create_instance(&mut self) -> io::Result<NamedPipeServer> {
            let first = std::mem::take(&mut self.first);
            let mut options = ServerOptions::new();
            if first {
                // Prevents a squatter from creating a pipe with the same name
                // before the daemon does.
                options.first_pipe_instance(true);
            }
            options.create(&self.path)
        }
    }

    /// Listening named pipe. New pipe instances are armed ahead of time so
    /// several UI clients can connect while one is being served.
    pub struct IpcListener {
        state: PipeState,
    }

    impl IpcListener {
        pub async fn bind(endpoint: &Endpoint) -> IpcResult<Self> {
            let path = endpoint
                .pipe_name()
                .ok_or(IpcError::UnsupportedEndpoint)?
                .to_owned();
            let mut state = PipeState {
                path,
                pending: None,
                first: true,
            };
            let first_instance = state.create_instance()?;
            state.pending = Some(first_instance);
            Ok(Self { state })
        }

        pub async fn accept(&mut self) -> IpcResult<IpcStream> {
            loop {
                let server = match self.state.pending.take() {
                    Some(server) => server,
                    None => self.state.create_instance()?,
                };

                match server.connect().await {
                    Ok(()) => {
                        // Arm the next instance before serving this client.
                        let next = self.state.create_instance()?;
                        self.state.pending = Some(next);
                        return Ok(IpcStream::Server(server));
                    }
                    // ERROR_NO_DATA: the client went away before the handshake
                    // completed. Drop this instance and wait for the next one.
                    Err(error)
                        if matches!(error.raw_os_error(), Some(ERROR_NO_DATA) | Some(ERROR_PIPE_BUSY)) =>
                    {
                        continue;
                    }
                    Err(error) => return Err(IpcError::Io(error)),
                }
            }
        }

        /// Full pipe path the listener is bound to.
        pub fn local_name(&self) -> &str {
            &self.state.path
        }
    }

    pub async fn connect(endpoint: &Endpoint) -> IpcResult<IpcStream> {
        let path = endpoint.pipe_name().ok_or(IpcError::UnsupportedEndpoint)?;
        let client = ClientOptions::new().open(path)?;
        Ok(IpcStream::Client(client))
    }

    pub(crate) fn is_retryable_connect_error(error: &io::Error) -> bool {
        matches!(
            error.raw_os_error(),
            Some(ERROR_FILE_NOT_FOUND) | Some(ERROR_PIPE_BUSY) | Some(ERROR_NO_DATA)
        )
    }
}

pub use platform::{IpcListener, IpcStream, connect};

/// Connects to the daemon, retrying while the endpoint is not ready yet
/// (daemon starting, pipe/port busy). `retries` is the number of *additional*
/// attempts after the first one.
pub async fn connect_with_retry(
    endpoint: &Endpoint,
    retries: u32,
    delay: Duration,
) -> IpcResult<IpcStream> {
    let mut retries_done: u32 = 0;
    loop {
        match connect(endpoint).await {
            Ok(stream) => return Ok(stream),
            Err(IpcError::Io(error))
                if retries_done < retries && is_retryable_connect_error(&error) =>
            {
                retries_done += 1;
                tokio::time::sleep(delay).await;
            }
            Err(IpcError::Io(last)) => {
                return Err(IpcError::ConnectFailed {
                    endpoint: endpoint.display(),
                    attempts: retries_done + 1,
                    last,
                });
            }
            Err(other) => return Err(other),
        }
    }
}

fn is_retryable_connect_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            error.kind(),
            std::io::ErrorKind::NotFound
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::Interrupted
                | std::io::ErrorKind::WouldBlock
                | std::io::ErrorKind::TimedOut
        )
    }
    #[cfg(windows)]
    {
        platform::is_retryable_connect_error(error)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

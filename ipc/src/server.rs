//! `core-daemon` side of the IPC channel.

use crate::connection::Connection;
use crate::endpoint::Endpoint;
use crate::error::IpcResult;
use crate::protocol::{DaemonMessage, ErrorPayload, Event, Request, RequestId, Response, ResponsePayload};
use crate::transport::{IpcListener, IpcStream};

/// Accepts incoming UI connections.
pub struct DaemonListener {
    listener: IpcListener,
}

impl DaemonListener {
    /// Binds the daemon endpoint.
    ///
    /// * Unix: removes a stale socket file, refuses to steal a live daemon's
    ///   socket, binds with mode `0600`.
    /// * Windows: creates the first named-pipe instance with
    ///   `first_pipe_instance(true)` so another process cannot squat the name.
    pub async fn bind(endpoint: &Endpoint) -> IpcResult<Self> {
        let listener = IpcListener::bind(endpoint).await?;
        Ok(Self { listener })
    }

    /// Waits for the next UI client and returns its connection.
    pub async fn accept(&mut self) -> IpcResult<DaemonConnection> {
        let stream = self.listener.accept().await?;
        Ok(DaemonConnection::new(stream))
    }
}

/// One connected UI client as seen by the daemon.
///
/// Notifications ([`DaemonConnection::send_event`]) and responses
/// ([`DaemonConnection::respond_ok`] / [`DaemonConnection::respond_err`])
/// share the same ordered stream.
pub struct DaemonConnection {
    conn: Connection,
}

impl DaemonConnection {
    pub fn new(stream: IpcStream) -> Self {
        Self {
            conn: Connection::new(stream),
        }
    }

    /// Receives the next request. Returns `Ok(None)` on clean disconnect.
    ///
    /// Cancel-safe, so it can be raced against shutdown signals or broadcast
    /// event channels in `tokio::select!`. Note that a request is consumed
    /// only if this future is polled to completion.
    pub async fn recv_request(&mut self) -> IpcResult<Option<Request>> {
        self.conn.recv_opt().await
    }

    /// Sends a pre-built message.
    pub async fn send(&mut self, message: DaemonMessage) -> IpcResult<()> {
        self.conn.send(&message).await
    }

    /// Sends a full [`Response`] envelope.
    pub async fn respond(&mut self, response: Response) -> IpcResult<()> {
        self.send(DaemonMessage::Response(response)).await
    }

    /// Responds to `id` with a success payload.
    pub async fn respond_ok(&mut self, id: RequestId, payload: ResponsePayload) -> IpcResult<()> {
        self.respond(Response::ok(id, payload)).await
    }

    /// Responds to `id` with an application-level error.
    pub async fn respond_err(&mut self, id: RequestId, error: ErrorPayload) -> IpcResult<()> {
        self.respond(Response::err(id, error)).await
    }

    /// Pushes an unsolicited event to the UI.
    pub async fn send_event(&mut self, event: Event) -> IpcResult<()> {
        self.send(DaemonMessage::Event(event)).await
    }
}

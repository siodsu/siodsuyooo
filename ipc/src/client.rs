//! `ui-client` side of the IPC channel.

use std::collections::VecDeque;
use std::time::Duration;

use crate::connection::Connection;
use crate::endpoint::Endpoint;
use crate::error::{IpcError, IpcResult};
use crate::protocol::{
    Command, DaemonMessage, Event, Request, RequestId, ResponsePayload,
};
use crate::transport::{self, DEFAULT_CONNECT_RETRIES, DEFAULT_CONNECT_RETRY_DELAY};

/// Async client used by the UI process to talk to `core-daemon`.
///
/// A single connection multiplexes request/response pairs (matched by
/// [`RequestId`]) with unsolicited [`Event`]s pushed by the daemon.
pub struct UiClient {
    conn: Connection,
    next_request_id: RequestId,
    pending_events: VecDeque<Event>,
}

impl UiClient {
    /// Connects to the daemon once; fails immediately if it is not running.
    pub async fn connect(endpoint: &Endpoint) -> IpcResult<Self> {
        let stream = transport::connect(endpoint).await?;
        Ok(Self::from_stream(stream))
    }

    /// Connects, retrying while the daemon is starting up.
    pub async fn connect_with_retry(
        endpoint: &Endpoint,
        retries: u32,
        delay: Duration,
    ) -> IpcResult<Self> {
        let stream = transport::connect_with_retry(endpoint, retries, delay).await?;
        Ok(Self::from_stream(stream))
    }

    /// Connects with the default startup retry policy (20 x 50 ms).
    pub async fn connect_default(endpoint: &Endpoint) -> IpcResult<Self> {
        Self::connect_with_retry(endpoint, DEFAULT_CONNECT_RETRIES, DEFAULT_CONNECT_RETRY_DELAY)
            .await
    }

    fn from_stream(stream: transport::IpcStream) -> Self {
        Self {
            conn: Connection::new(stream),
            next_request_id: 1,
            pending_events: VecDeque::new(),
        }
    }

    fn allocate_id(&mut self) -> RequestId {
        let id = self.next_request_id;
        // Id 0 is never used so logs/debug output stay unambiguous.
        let next = id.wrapping_add(1);
        self.next_request_id = if next == 0 { 1 } else { next };
        id
    }

    /// Sends a command without waiting for its response and returns the
    /// request id. Use [`UiClient::next_message`] / [`UiClient::next_event`]
    /// to keep consuming traffic.
    pub async fn submit(&mut self, command: Command) -> IpcResult<RequestId> {
        let id = self.allocate_id();
        self.conn.send(&Request::new(id, command)).await?;
        Ok(id)
    }

    /// Reads the next message from the daemon (a response or an event).
    pub async fn next_message(&mut self) -> IpcResult<DaemonMessage> {
        self.conn.recv().await
    }

    /// Returns the next event, draining events buffered while waiting for an
    /// earlier [`UiClient::call`]. Stray responses (for requests submitted via
    /// [`UiClient::submit`]) are skipped.
    pub async fn next_event(&mut self) -> IpcResult<Event> {
        if let Some(event) = self.pending_events.pop_front() {
            return Ok(event);
        }
        loop {
            match self.conn.recv::<DaemonMessage>().await? {
                DaemonMessage::Event(event) => return Ok(event),
                DaemonMessage::Response(_) => continue,
            }
        }
    }

    /// Pops an event that was buffered while a [`UiClient::call`] was waiting
    /// for its response. Returns `None` without blocking.
    pub fn try_pop_event(&mut self) -> Option<Event> {
        self.pending_events.pop_front()
    }

    /// Sends `command` and waits for the matching response.
    ///
    /// Events that arrive before the response are buffered and returned later
    /// by [`UiClient::next_event`] / [`UiClient::try_pop_event`], so no event
    /// is lost. A daemon-side error is returned as [`IpcError::Remote`].
    pub async fn call(&mut self, command: Command) -> IpcResult<ResponsePayload> {
        let id = self.submit(command).await?;
        loop {
            match self.conn.recv::<DaemonMessage>().await? {
                DaemonMessage::Event(event) => self.pending_events.push_back(event),
                DaemonMessage::Response(response) if response.id == id => {
                    return response.into_result().map_err(IpcError::Remote);
                }
                // Stale response for a request submitted via `submit()`.
                DaemonMessage::Response(_) => continue,
            }
        }
    }

    /// Number of events buffered during [`UiClient::call`].
    pub fn pending_event_count(&self) -> usize {
        self.pending_events.len()
    }
}

//! # ipc
//!
//! Control-plane IPC for the two-process proxy client: the background
//! `core-daemon` owns the network engine, while the unloadable `ui-client`
//! talks to it over a local, length-prefixed message channel.
//!
//! ## Wire format
//!
//! Every message is one JSON document framed with a big-endian `u32` length
//! prefix (see [`frame`]). The maximum payload is [`MAX_FRAME_BYTES`].
//!
//! ## Transports
//!
//! * Linux / Android / iOS: Unix domain socket ([`Endpoint::unix`],
//!   [`Endpoint::default_for`]).
//! * Windows: named pipe `\\.\pipe\<name>` ([`Endpoint::named_pipe`]).
//!
//! ## Typical usage
//!
//! Daemon side:
//!
//! ```no_run
//! use ipc::{DaemonListener, Endpoint, ErrorPayload, ErrorCode, ResponsePayload};
//!
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let endpoint = Endpoint::default_for("org.example.myproxy");
//! let mut listener = DaemonListener::bind(&endpoint).await?;
//! let mut conn = listener.accept().await?;
//! while let Some(request) = conn.recv_request().await? {
//!     match request.command {
//!         ipc::Command::GetStatus(_) => {
//!             conn.respond_err(
//!                 request.id,
//!                 ErrorPayload::new(ErrorCode::Internal, "not ready"),
//!             )
//!             .await?;
//!         }
//!         _ => conn.respond_ok(request.id, ResponsePayload::Ack).await?,
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! UI side:
//!
//! ```no_run
//! use ipc::{Command, Endpoint, UiClient};
//!
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let endpoint = Endpoint::default_for("org.example.myproxy");
//! let mut ui = UiClient::connect_default(&endpoint).await?;
//! ui.call(Command::connect(1)).await?;
//! let event = ui.next_event().await?;
//! println!("{}", event.name());
//! # Ok(())
//! # }
//! ```

pub mod client;
mod connection;
pub mod endpoint;
pub mod error;
pub mod frame;
pub mod protocol;
pub mod server;
pub mod transport;

pub use client::UiClient;
pub use connection::Connection;
pub use endpoint::Endpoint;
pub use error::{IpcError, IpcResult};
pub use frame::{FrameCodec, MAX_FRAME_BYTES};
pub use protocol::*;
pub use server::{DaemonConnection, DaemonListener};
pub use transport::{
    DEFAULT_CONNECT_RETRIES, DEFAULT_CONNECT_RETRY_DELAY, IpcListener, IpcStream,
    connect_with_retry,
};

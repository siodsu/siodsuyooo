//! Background IPC worker: owns the async `UiClient` on a dedicated thread and
//! exchanges plain messages with the synchronous egui UI.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use ipc::{Command, Endpoint, Event, IpcError, ResponsePayload, StatusSnapshot, UiClient};
use tokio::sync::mpsc::UnboundedSender;

use crate::autostart;

/// Identifies which UI request a response belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestTag {
    Connect,
    Disconnect,
    SwitchNode,
    UpdateSub,
    Emulation,
    AutoSelect,
    TvPair,
    PingAll,
    PingSingle,
    WorkMode,
}

/// UI -> worker requests.
pub enum Request {
    Command { tag: RequestTag, command: Command },
}

/// Worker -> UI updates.
pub enum Update {
    /// Successfully connected to `core-daemon`.
    Connected,
    /// Connection failed or was lost.
    Disconnected(String),
    /// Fresh daemon status snapshot.
    Status(StatusSnapshot),
    /// Pushed daemon event.
    Event(Event),
    /// Result of a command sent from the UI.
    Result {
        tag: RequestTag,
        result: Result<ResponsePayload, String>,
    },
}

/// Handle to the background worker thread.
pub struct Worker {
    requests: UnboundedSender<Request>,
    pub updates: Receiver<Update>,
}

impl Worker {
    /// Queues a command for the daemon.
    pub fn send(&self, tag: RequestTag, command: Command) {
        let _ = self.requests.send(Request::Command { tag, command });
    }
}

enum Wake {
    Request(Option<Request>),
    Event(Result<Event, IpcError>),
    Tick,
}

/// Spawns the IPC worker thread for `endpoint`.
pub fn spawn(endpoint: Endpoint) -> Worker {
    let (request_tx, mut request_rx) = tokio::sync::mpsc::unbounded_channel::<Request>();
    let (update_tx, update_rx) = channel::<Update>();
    let spawn_tx = update_tx.clone();

    let spawn_result = std::thread::Builder::new()
        .name("ipc-worker".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = update_tx.send(Update::Disconnected(format!(
                        "cannot start tokio runtime: {error}"
                    )));
                    return;
                }
            };
            runtime.block_on(worker_main(endpoint, &mut request_rx, &update_tx));
        });

    if let Err(error) = spawn_result {
        let _ = spawn_tx.send(Update::Disconnected(format!(
            "cannot start IPC worker thread: {error}"
        )));
    }

    Worker {
        requests: request_tx,
        updates: update_rx,
    }
}

/// Connects to `core-daemon`; if the IPC endpoint is not reachable yet, spawns
/// the daemon in the background and waits for it to come up.
async fn connect_or_autostart(endpoint: &Endpoint, update_tx: &Sender<Update>) -> Option<UiClient> {
    match UiClient::connect_default(endpoint).await {
        Ok(client) => {
            let _ = update_tx.send(Update::Connected);
            return Some(client);
        }
        Err(first_error) => {
            // Auto-start the daemon next to the UI binary.
            if let Err(reason) = autostart::spawn_daemon(endpoint) {
                let _ = update_tx.send(Update::Disconnected(format!(
                    "{first_error}; autostart failed: {reason}"
                )));
                return None;
            }
            // Wait up to ~12s for the freshly spawned daemon to bind IPC.
            for _ in 0..60 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if let Ok(client) = UiClient::connect(endpoint).await {
                    let _ = update_tx.send(Update::Connected);
                    return Some(client);
                }
            }
            let _ = update_tx.send(Update::Disconnected(format!(
                "{first_error}; core-daemon did not start in time"
            )));
            None
        }
    }
}

async fn worker_main(
    endpoint: Endpoint,
    request_rx: &mut tokio::sync::mpsc::UnboundedReceiver<Request>,
    update_tx: &Sender<Update>,
) {
    let mut client = match connect_or_autostart(&endpoint, update_tx).await {
        Some(client) => client,
        None => return,
    };

    push_status(&mut client, update_tx).await;

    let mut status_interval = tokio::time::interval(Duration::from_secs(2));
    status_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    status_interval.tick().await;

    loop {
        let wake = {
            tokio::select! {
                request = request_rx.recv() => Wake::Request(request),
                event = client.next_event() => Wake::Event(event),
                _ = status_interval.tick() => Wake::Tick,
            }
        };
        match wake {
            Wake::Request(None) => break,
            Wake::Tick => {
                push_status(&mut client, update_tx).await;
            }
            Wake::Request(Some(Request::Command { tag, command })) => {
                let result = client.call(command).await.map_err(|error| error.to_string());
                let _ = update_tx.send(Update::Result { tag, result });
                push_status(&mut client, update_tx).await;
            }
            Wake::Event(Ok(event)) => {
                let _ = update_tx.send(Update::Event(event));
            }
            Wake::Event(Err(error)) => {
                let _ = update_tx.send(Update::Disconnected(error.to_string()));
                break;
            }
        }
    }
}

async fn push_status(client: &mut UiClient, update_tx: &Sender<Update>) {
    if let Ok(ResponsePayload::Status(snapshot)) = client.call(Command::get_status()).await {
        let _ = update_tx.send(Update::Status(snapshot));
    }
}

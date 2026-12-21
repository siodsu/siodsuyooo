//! End-to-end transport tests: real Unix socket on unix targets, real named
//! pipe on Windows.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use ipc::{
    Command, ConnectionPhase, DaemonListener, Endpoint, ErrorCode, ErrorPayload, Event, IpcError,
    NodeSummary, ProfileInfo, ResponsePayload, RouteMode, StatusChanged, StatusSnapshot, UiClient,
    transport,
};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn unique_endpoint() -> Endpoint {
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = format!("myproxy-ipc-test-{}-{}", std::process::id(), sequence);

    #[cfg(unix)]
    {
        Endpoint::unix(std::env::temp_dir().join(format!("{name}.sock")))
    }

    #[cfg(windows)]
    {
        Endpoint::named_pipe(format!("{name}.ipc"))
    }
}

#[tokio::test]
async fn request_response_and_events_roundtrip() {
    let endpoint = unique_endpoint();
    let mut listener = DaemonListener::bind(&endpoint).await.expect("bind");

    let server = tokio::spawn(async move {
        let mut conn = listener.accept().await.expect("accept");

        // Event pushed before the client sends anything: the client must
        // buffer it while waiting for the response to its first call.
        conn.send_event(Event::StatusChanged(StatusChanged {
            phase: ConnectionPhase::Connecting,
            node_id: Some(5),
            node_name: Some("Test".into()),
            route_mode: RouteMode::Rules,
            since_unix: 100,
        }))
        .await
        .expect("send initial event");

        loop {
            let Some(request) = conn.recv_request().await.expect("recv request") else {
                break;
            };
            match request.command {
                Command::GetStatus(_) => {
                    conn.respond_ok(
                        request.id,
                        ResponsePayload::Status(StatusSnapshot {
                            phase: ConnectionPhase::Connecting,
                            node_id: Some(5),
                            node_name: Some("Test".into()),
                            route_mode: RouteMode::Rules,
                            since_unix: 100,
                            uptime_secs: 0,
                            rx_bytes: 0,
                            tx_bytes: 0,
                            nodes: vec![NodeSummary {
                                id: 5,
                                name: "Test".into(),
                                protocol: "VLESS".into(),
                            }],
                            profile: ProfileInfo::default(),
                            emulation: ipc::EmulationMode::Native,
                            daemon_version: "0.1.0".into(),
                        }),
                    )
                    .await
                    .expect("respond status");
                }
                Command::Disconnect(_) => {
                    conn.respond_ok(request.id, ResponsePayload::Ack)
                        .await
                        .expect("respond ack");
                    conn.send_event(Event::StatusChanged(StatusChanged {
                        phase: ConnectionPhase::Disconnected,
                        node_id: None,
                        node_name: None,
                        route_mode: RouteMode::Rules,
                        since_unix: 101,
                    }))
                    .await
                    .expect("send disconnect event");
                }
                _ => {
                    conn.respond_err(
                        request.id,
                        ErrorPayload::new(ErrorCode::InvalidArgument, "unexpected command"),
                    )
                    .await
                    .expect("respond error");
                }
            }
        }
    });

    let mut client = UiClient::connect_default(&endpoint)
        .await
        .expect("connect to daemon");

    let payload = client.call(Command::get_status()).await.expect("status");
    match payload {
        ResponsePayload::Status(snapshot) => {
            assert_eq!(snapshot.phase, ConnectionPhase::Connecting);
            assert_eq!(snapshot.node_id, Some(5));
            assert_eq!(snapshot.nodes.len(), 1);
            assert_eq!(snapshot.daemon_version, "0.1.0");
        }
        other => panic!("unexpected payload: {other:?}"),
    }

    // The event that raced with the GetStatus response was preserved.
    assert_eq!(client.pending_event_count(), 1);
    match client.next_event().await.expect("buffered event") {
        Event::StatusChanged(changed) => {
            assert_eq!(changed.phase, ConnectionPhase::Connecting);
            assert_eq!(changed.node_id, Some(5));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let ack = client.call(Command::disconnect()).await.expect("ack");
    assert_eq!(ack, ResponsePayload::Ack);

    match client.next_event().await.expect("disconnect event") {
        Event::StatusChanged(changed) => {
            assert_eq!(changed.phase, ConnectionPhase::Disconnected);
            assert_eq!(changed.node_id, None);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Dropping the client closes the transport; the daemon must observe a
    // clean EOF instead of hanging or erroring.
    drop(client);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}

#[tokio::test]
async fn remote_errors_surface_as_remote() {
    let endpoint = unique_endpoint();
    let mut listener = DaemonListener::bind(&endpoint).await.expect("bind");

    let server = tokio::spawn(async move {
        let mut conn = listener.accept().await.expect("accept");
        let request = conn
            .recv_request()
            .await
            .expect("recv")
            .expect("request present");
        assert_eq!(request.id, 1);
        conn.respond_err(
            request.id,
            ErrorPayload::new(ErrorCode::NodeNotFound, "node 42 does not exist"),
        )
        .await
        .expect("respond error");
    });

    let mut client = UiClient::connect(&endpoint).await.expect("connect");
    let error = client.call(Command::connect(42)).await.unwrap_err();
    let remote = error.as_remote().expect("remote error payload");
    assert_eq!(remote.code, ErrorCode::NodeNotFound);
    assert_eq!(remote.message, "node 42 does not exist");
    assert!(!error.is_closed());

    server.await.expect("server task");
}

#[tokio::test]
async fn second_daemon_cannot_bind_same_endpoint() {
    let endpoint = unique_endpoint();
    let _first = DaemonListener::bind(&endpoint).await.expect("first bind");
    let second = DaemonListener::bind(&endpoint).await;
    assert!(second.is_err(), "second daemon must not steal the endpoint");
}

#[tokio::test]
async fn connect_retry_reports_attempt_count() {
    let endpoint = unique_endpoint();
    match transport::connect_with_retry(&endpoint, 2, Duration::from_millis(5)).await {
        Ok(_) => panic!("connection unexpectedly succeeded"),
        Err(IpcError::ConnectFailed {
            attempts, endpoint: reported, ..
        }) => {
            assert_eq!(attempts, 3);
            assert_eq!(reported, endpoint.display());
        }
        Err(other) => panic!("unexpected error: {other}"),
    }
}

#[tokio::test]
async fn concurrent_clients_receive_their_own_responses() {
    let endpoint = unique_endpoint();
    let mut listener = DaemonListener::bind(&endpoint).await.expect("bind");

    let server = tokio::spawn(async move {
        for expected_node in [1u32, 2u32] {
            let mut conn = listener.accept().await.expect("accept");
            let request = conn
                .recv_request()
                .await
                .expect("recv")
                .expect("request present");
            match request.command {
                Command::Connect(connect) => {
                    assert_eq!(connect.node_id, expected_node);
                    conn.respond_ok(request.id, ResponsePayload::Ack)
                        .await
                        .expect("respond ack");
                }
                other => panic!("unexpected command: {other:?}"),
            }
        }
    });

    // Second client connects while the first one is being served; the
    // listener must have armed the next pipe/socket instance already.
    let mut first = UiClient::connect(&endpoint).await.expect("first connect");
    let second_endpoint = endpoint.clone();
    let second_task =
        tokio::spawn(async move { UiClient::connect(&second_endpoint).await.expect("second connect") });

    assert_eq!(
        first.call(Command::connect(1)).await.expect("first call"),
        ResponsePayload::Ack
    );
    let mut second = second_task.await.expect("second connect task");
    assert_eq!(
        second.call(Command::connect(2)).await.expect("second call"),
        ResponsePayload::Ack
    );

    server.await.expect("server task");
}

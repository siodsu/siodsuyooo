//! Native Windows toast notifications (via `notify-rust`).
//!
//! Best-effort, sent from a detached thread so a missing/slow notification
//! service never blocks the caller.

/// Notify that the active node went down.
pub fn node_down(node_name: &str, reason: &str) {
    send(
        "MyProxy: соединение потеряно",
        &format!("Сервер «{node_name}» недоступен: {reason}"),
    );
}

/// Notify that the daemon automatically switched to another node.
pub fn auto_switched(from_name: &str, to_name: &str, reason: &str) {
    send(
        "MyProxy: автопереключение",
        &format!("{from_name} → {to_name} ({reason})"),
    );
}

fn send(summary: &str, body: &str) {
    let summary = summary.to_owned();
    let body = body.to_owned();
    std::thread::Builder::new()
        .name("notify".to_owned())
        .spawn(move || {
            let _ = notify_rust::Notification::new()
                .appname("MyProxy")
                .summary(&summary)
                .body(&body)
                .show();
        })
        .ok();
}

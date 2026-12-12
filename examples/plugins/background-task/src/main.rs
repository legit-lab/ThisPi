use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use pi_ext_sdk::{Error, Extension, Host, Result};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

const DELAY: Duration = Duration::from_secs(3);
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(2);
const MESSAGE: &str = "ThisPi background task finished";

enum Reminder {
    Waiting,
    Running(JoinHandle<()>),
    Stopped,
}

async fn notify_after_delay(host: Host) {
    sleep(DELAY).await;
    match timeout(NOTIFY_TIMEOUT, host.notify_info(MESSAGE)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => pi_ext_sdk::warn!("Background notification failed: {error}"),
        Err(_) => pi_ext_sdk::warn!("Background notification timed out"),
    }
}

async fn stop_reminder(reminder: &Mutex<Reminder>) -> Result<()> {
    let previous = {
        let mut reminder = reminder.lock().await;
        std::mem::replace(&mut *reminder, Reminder::Stopped)
    };
    if let Reminder::Running(task) = previous {
        task.abort();
        match task.await {
            Ok(()) => {}
            Err(error) if error.is_cancelled() => {}
            Err(error) => return Err(Error::msg(error)),
        }
    }
    Ok(())
}

fn extension() -> Extension {
    let reminder = Arc::new(Mutex::new(Reminder::Waiting));
    let startup = Arc::clone(&reminder);
    Extension::new("background-task")
        .on_start(move |host| {
            let reminder = Arc::clone(&startup);
            async move {
                if host.has_ui() {
                    let mut reminder = reminder.lock().await;
                    if matches!(*reminder, Reminder::Waiting) {
                        *reminder = Reminder::Running(tokio::spawn(notify_after_delay(host)));
                    }
                }
                Ok(())
            }
        })
        .on_shutdown(move |_| {
            let reminder = Arc::clone(&reminder);
            async move { stop_reminder(&reminder).await }
        })
}

fn main() -> ExitCode {
    extension().run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_ext_sdk::serde_json::json;
    use pi_ext_sdk::test_util::{TestHost, ctx};
    use tokio::time::Instant;

    async fn start_session(host: &mut TestHost, id: u64) {
        host.request(id, "event", json!({"name": "session_start", "event": {}, "ctx": ctx()})).await;
        assert!(host.expect_response(id).await["error"].is_null());
    }

    #[tokio::test(start_paused = true)]
    async fn first_session_sends_one_delayed_notification() {
        let mut host = TestHost::start(extension());
        let registration = host.initialize().await;
        assert_eq!(registration["events"], json!(["session_start"]));

        let started = Instant::now();
        start_session(&mut host, 1).await;
        let (id, params) = host.expect_request("ui.notify").await;
        assert!(started.elapsed() >= DELAY);
        assert_eq!(params["message"], MESSAGE);
        host.answer(&id, json!(null)).await;

        start_session(&mut host, 2).await;
        assert!(timeout(DELAY + Duration::from_secs(1), host.recv()).await.is_err());
        host.finish().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_cancels_the_pending_notification() {
        let mut host = TestHost::start(extension());
        host.initialize().await;
        start_session(&mut host, 1).await;
        sleep(Duration::from_secs(1)).await;

        host.request(2, "shutdown", json!({})).await;
        assert!(host.expect_response(2).await["error"].is_null());
        assert!(timeout(DELAY, host.recv()).await.is_err());
        host.finish().await.unwrap();
    }
}

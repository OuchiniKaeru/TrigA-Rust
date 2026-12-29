use crate::{workflow::context::RunContext, AppError};
use std::collections::HashMap;

const NOTIFICATION_TIMEOUT_MS: u32 = 5_000;

fn retain_notification_handle_until_closed<T, F>(handle: T, wait_until_closed: F)
where
    T: Send + 'static,
    F: FnOnce(T) + Send + 'static,
{
    std::thread::spawn(move || wait_until_closed(handle));
}

/// notification.log: records a log message as node output (existing logging).
pub fn execute(
    config: &serde_json::Value,
    ctx: &RunContext,
) -> Result<HashMap<String, serde_json::Value>, AppError> {
    let resolved = ctx.resolve(config).map_err(AppError::Validation)?;
    let message = match resolved.get("message") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
        None => String::new(),
    };
    let level = resolved
        .get("level")
        .and_then(|v| v.as_str())
        .unwrap_or("info")
        .to_string();
    let mut out = HashMap::new();
    out.insert("message".into(), serde_json::Value::String(message));
    out.insert("level".into(), serde_json::Value::String(level));
    Ok(out)
}

/// notify.desktop: OS desktop notification (Linux/Windows/macOS).
/// Best-effort: headless environments return delivered=false instead of
/// failing the workflow (use notification.log for guaranteed history).
/// Config: {title?: string|$ref (default "TrigA"), message: string|$ref,
///   level?: info|warning|error|success, timeout_ms?: 5000}
/// Outputs: {delivered: bool, title, message}
pub fn execute_desktop(
    config: &serde_json::Value,
    ctx: &RunContext,
) -> Result<HashMap<String, serde_json::Value>, AppError> {
    let resolved = ctx.resolve(config).map_err(AppError::Validation)?;
    let title = match resolved.get("title") {
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
            crate::workflow::model::truncate_text(s.trim(), 120)
        }
        _ => "TrigA".to_string(),
    };
    let message = match resolved.get("message") {
        Some(serde_json::Value::String(s)) => {
            crate::workflow::model::truncate_text(s, 500)
        }
        Some(other) => crate::workflow::model::truncate_text(
            &serde_json::to_string(other).unwrap_or_default(),
            500,
        ),
        None => String::new(),
    };
    if message.trim().is_empty() {
        return Err(AppError::Validation(
            "notify.desktop: message is required".into(),
        ));
    }
    let level = resolved
        .get("level")
        .and_then(|v| v.as_str())
        .unwrap_or("info")
        .to_lowercase();
    if !matches!(
        level.as_str(),
        "info" | "warning" | "error" | "success"
    ) {
        return Err(AppError::Validation(format!(
            "notify.desktop: unknown level '{level}'"
        )));
    }
    let delivered = try_notify(&title, &message, &level);
    let mut out = HashMap::new();
    out.insert("delivered".into(), serde_json::Value::Bool(delivered));
    out.insert("title".into(), serde_json::Value::String(title));
    out.insert("message".into(), serde_json::Value::String(message));
    Ok(out)
}

pub fn format_completion_notification(
    name: &str,
    status: &str,
    error: Option<&str>,
) -> Option<(String, String, &'static str)> {
    let display_name = if name.trim().is_empty() { "TrigA" } else { name.trim() };
    match status {
        "success" => Some((
            "TrigA".to_string(),
            format!("「{display_name}」が完了しました。"),
            "success",
        )),
        "failed" => {
            let body = match error.map(str::trim).filter(|s| !s.is_empty()) {
                Some(err) => {
                    let snippet = crate::workflow::model::truncate_text(err, 160);
                    format!("「{display_name}」が失敗しました: {snippet}")
                }
                None => format!("「{display_name}」が失敗しました。"),
            };
            Some(("TrigA".to_string(), body, "error"))
        }
        "timeout" => Some((
            "TrigA".to_string(),
            format!("「{display_name}」がタイムアウトしました。"),
            "error",
        )),
        _ => None,
    }
}

pub async fn notify_completion_if_enabled(
    pool: &sqlx::SqlitePool,
    name: &str,
    status: &str,
    error: Option<&str>,
) {
    let Some((title, message, level)) = format_completion_notification(name, status, error) else {
        return;
    };
    let enabled = crate::storage::repository::get_app_settings(pool)
        .await
        .map(|s| s.notify_on_completion)
        .unwrap_or(true);
    if !enabled {
        return;
    }
    if std::env::var("TRIGA_DISABLE_NOTIFICATIONS")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
    {
        return;
    }
    let level_owned = level.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        try_notify(&title, &message, &level_owned);
    })
    .await;
}

pub fn try_notify(title: &str, message: &str, level: &str) -> bool {
    let mut n = notify_rust::Notification::new();
    n.summary(title)
        .body(message)
        .timeout(notify_rust::Timeout::Milliseconds(NOTIFICATION_TIMEOUT_MS));
    match level {
        "error" => {
            n.urgency(notify_rust::Urgency::Critical);
        }
        "warning" => {
            n.urgency(notify_rust::Urgency::Normal);
        }
        _ => {
            n.urgency(notify_rust::Urgency::Low);
        }
    }
    // Keep the D-Bus sender alive until the desktop notification closes.
    match n.show() {
        Ok(handle) => {
            retain_notification_handle_until_closed(handle, |handle| {
                handle.on_close(|_| {});
            });
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, TryRecvError};
    use std::time::Duration;

    struct DropSignal(mpsc::Sender<()>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn keeps_notification_handle_alive_until_closed() {
        let (close_tx, close_rx) = mpsc::channel();
        let (dropped_tx, dropped_rx) = mpsc::channel();

        retain_notification_handle_until_closed(DropSignal(dropped_tx), move |handle| {
            let _ = close_rx.recv();
            drop(handle);
        });

        assert!(matches!(dropped_rx.try_recv(), Err(TryRecvError::Empty)));
        close_tx.send(()).unwrap();
        dropped_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    }

    #[test]
    fn formats_completion_messages_and_skips_non_terminal_states() {
        let ok = format_completion_notification("Backup", "success", None).unwrap();
        assert_eq!(ok.0, "TrigA");
        assert!(ok.1.contains("Backup"));
        assert_eq!(ok.2, "success");

        let failed = format_completion_notification("Sync", "failed", Some("exit 1")).unwrap();
        assert!(failed.1.contains("Sync"));
        assert!(failed.1.contains("exit 1"));
        assert_eq!(failed.2, "error");

        let timeout = format_completion_notification("Job", "timeout", None).unwrap();
        assert!(timeout.1.contains("Job"));
        assert_eq!(timeout.2, "error");

        assert!(format_completion_notification("Job", "skipped", None).is_none());
        assert!(format_completion_notification("Job", "cancelled", None).is_none());
    }
}

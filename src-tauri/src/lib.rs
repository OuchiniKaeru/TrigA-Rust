pub mod actions;
pub mod api;
pub mod commands;
pub mod core;
pub mod engine;
pub mod services;
pub mod storage;
pub mod triggers;
pub mod workflow;

use std::sync::Arc;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, WindowEvent,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("validation error: {0}")]
    Validation(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("security error: {0}")]
    Security(String),
    #[error("action error: {0}")]
    Action(String),
    #[error("process error: {0}")]
    Process(String),
    #[error("action timed out")]
    Timeout,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("trigger error: {0}")]
    Trigger(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("cancelled: {0}")]
    Cancelled(String),
    #[error("workflow error: {0}")]
    Workflow(String),
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn run() {
    let runtime = tokio::runtime::Runtime::new().expect("failed to create Tokio runtime");
    let state = runtime.block_on(async {
        let data_home = storage::database::ensure_data_home()
            .expect("failed to prepare data directory");
        let pool = storage::database::connect(&storage::database::db_url(&data_home))
            .await
            .expect("failed to connect to SQLite");
        storage::database::migrate(&pool)
            .await
            .expect("failed to migrate SQLite");
        Arc::new(engine::application_service::AppState::new(
            pool,
            services::security::SecurityPolicy::default(),
        ))
    });
    let api_state = Arc::clone(&state);
    std::thread::spawn(move || {
        let api_runtime = tokio::runtime::Runtime::new().expect("failed to create API runtime");
        api_runtime.block_on(async move {
            let _ = triggers::watcher::start(Arc::clone(&api_state)).await;
            let _ = triggers::scheduler::start(Arc::clone(&api_state)).await;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:47821")
                .await
                .expect("failed to bind localhost API on 127.0.0.1:47821");
            axum::serve(listener, api::router(api_state))
                .await
                .expect("localhost API server stopped unexpectedly");
        });
    });
    tauri::Builder::default()
        .manage(state)
        .setup(|app| {
            let show = MenuItem::with_id(app, "show", "TrigA を表示", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "終了", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .tooltip("TrigA")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main_window(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_automations,
            commands::get_automation,
            commands::create_automation,
            commands::update_automation,
            commands::delete_automation,
            commands::enable_automation,
            commands::disable_automation,
            commands::run_automation,
            commands::list_history,
            commands::list_jobs,
            commands::get_job,
            commands::workflow::list_workflows,
            commands::workflow::get_workflow,
            commands::workflow::create_workflow,
            commands::workflow::update_workflow,
            commands::workflow::delete_workflow,
            commands::workflow::duplicate_workflow,
            commands::workflow::validate_workflow,
            commands::workflow::import_workflow_yaml,
            commands::workflow::export_workflow_yaml,
            commands::workflow::list_node_types,
            commands::workflow::run_workflow,
            commands::workflow::cancel_workflow_run,
            commands::workflow::get_workflow_run,
            commands::workflow::list_workflow_runs,
            commands::workflow::get_workflow_node_runs,
            commands::workflow::get_workflow_versions,
            commands::workflow::restore_workflow_version,
            commands::workflow::enable_workflow,
            commands::workflow::disable_workflow,
            commands::workflow::list_workflow_triggers,
            commands::workflow::attach_workflow_trigger,
            commands::workflow::detach_workflow_trigger,
            commands::workflow::parse_workflow_yaml,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Automation Manager");
}

#[cfg(test)]
mod validation_tests {
    use super::core::models::{AutomationDefinition, ExecutionPolicy, TriggerDefinition};
    use super::core::validation::validate_automation;

    #[test]
    fn rejects_zero_timeout() {
        let automation = AutomationDefinition::minimal(
            "invalid",
            TriggerDefinition::Manual,
            ExecutionPolicy {
                timeout_seconds: 0,
                ..ExecutionPolicy::default()
            },
        );

        assert!(validate_automation(&automation).is_err());
    }
}

mod announce;
mod backend;
mod commands;
mod dto;
#[cfg(test)]
mod tests;
mod tray;

use std::path::PathBuf;
use std::time::Duration;

use tauri::Manager;
use tauri_plugin_autostart::MacosLauncher;
use tracing_subscriber::EnvFilter;

use backend::{Backend, DATA_DIR_ENV};

/// How long quitting waits for friends to be told; a node that hangs must not keep the app.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let data_dir = std::env::var_os(DATA_DIR_ENV).map(PathBuf::from);

    let mut builder = tauri::Builder::default();
    // One instance per data dir: with the default one that is one per user, and launching the
    // app again shows it. An instance on its own data dir runs beside it.
    if data_dir.is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|handle, _, _| {
            tray::open_panel(handle, None)
        }));
    }
    builder
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .manage(tray::Shell::default())
        .manage(Backend::new(data_dir))
        .manage(coop_core::Updates::default())
        .invoke_handler(commands::handler())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            tray::setup(app.handle())?;
            announce::setup(app.handle())?;
            // Online for friends from launch on, whether or not the panel is ever opened.
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = handle.state::<Backend>().node(&handle).await {
                    tracing::error!("starting the node: {error}");
                }
            });
            #[cfg(unix)]
            tauri::async_runtime::spawn(quit_on_signal(app.handle().clone()));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Co-op for T3 Code")
        .run(|handle, event| match event {
            // A tray app keeps running with its window closed.
            tauri::RunEvent::ExitRequested {
                api, code: None, ..
            } => api.prevent_exit(),
            // Friends hear that this node is going away instead of waiting for it to time out.
            tauri::RunEvent::Exit => tauri::async_runtime::block_on(async {
                let backend = handle.state::<Backend>();
                if tokio::time::timeout(SHUTDOWN_TIMEOUT, backend.shutdown())
                    .await
                    .is_err()
                {
                    tracing::warn!("shutting the node down timed out");
                }
            }),
            _ => {}
        });
}

/// Quits like the tray's Quit on SIGTERM (logout, shutdown, `kill`) and SIGINT, so friends hear
/// that this node is going away.
#[cfg(unix)]
async fn quit_on_signal(handle: tauri::AppHandle) {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        tracing::warn!("can't listen for quit signals");
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    handle.exit(0);
}

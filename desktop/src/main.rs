//! DSP Panel desktop app. On start it asks (ui/index.html):
//!
//! - Standalone: the panel server runs inside the app and talks to the DSPs
//!   itself (DSP list and presets in the app's data folder).
//! - Server: the window shows a DSP Panel server, through a local bridge
//!   (bridge.rs).
//!
//! Either way the window loads the web panel from http://127.0.0.1.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;

use std::path::{Path, PathBuf};

use dsp_server::config::ServerConfig;
use dsp_server::download::{URL_SLOT, read_url_slot, url_slot};
use dsp_server::session::Timing;
use tauri::{AppHandle, Manager};

mod web {
    include!(concat!(env!("OUT_DIR"), "/web_client.rs"));
}

/// The server address a server's download page writes into the file.
static SERVER_URL: [u8; URL_SLOT] = url_slot();

/// Fixed port of the standalone server: the panel keeps its settings per
/// origin, and a second standalone instance (two connections to each DSP)
/// fails instead of starting.
const STANDALONE_PORT: u16 = 18444;

fn data_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map_err(|e| e.to_string())
}

/// Address for the server field: the one written in by the download, else
/// the last one used.
#[tauri::command]
fn initial_url(app: AppHandle) -> String {
    read_url_slot(&SERVER_URL)
        .or_else(|| std::fs::read_to_string(data_dir(&app).ok()?.join("last-server.txt")).ok())
        .unwrap_or_default()
}

#[tauri::command]
async fn standalone(app: AppHandle) -> Result<String, String> {
    let dir = data_dir(&app)?;
    let web = dir.join("web");
    write_web_client(&web).map_err(|e| format!("{}: {e}", web.display()))?;
    let config = ServerConfig {
        address: "127.0.0.1".into(),
        port: STANDALONE_PORT,
        tls_enabled: false,
        data_dir: dir.join("data"),
        web_root: web,
        ..ServerConfig::default()
    };
    let port = start_server(config)?;
    Ok(format!("http://127.0.0.1:{port}/"))
}

#[tauri::command]
async fn connect(app: AppHandle, url: String) -> Result<String, String> {
    let port = bridge::start(bridge::Target::parse(&url)?).await?;
    if let Ok(dir) = data_dir(&app) {
        let _ = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join("last-server.txt"), url.trim()));
    }
    Ok(format!("http://127.0.0.1:{port}/"))
}

/// The embedded web client as files (fresh each start: the names change with every build).
fn write_web_client(dir: &Path) -> std::io::Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    for (name, bytes) in web::WEB_CLIENT {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

/// Run the panel server on a thread of its own (it needs a current-thread
/// runtime with a LocalSet); returns its port once it listens.
fn start_server(config: ServerConfig) -> Result<u16, String> {
    // Check the port first: the server connects to the DSPs before it listens.
    if std::net::TcpListener::bind((config.address.as_str(), config.port)).is_err() {
        return Err(format!(
            "Port {} is in use – is DSP Panel already running in standalone mode?",
            config.port
        ));
    }
    let (started_tx, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(e) => return drop(started_tx.send(Err(e.to_string()))),
        };
        let local = tokio::task::LocalSet::new();
        local.block_on(&runtime, async move {
            match dsp_server::Server::start(config, Timing::default()).await {
                Ok(server) => {
                    let _ = started_tx.send(Ok(server.local_addr.port()));
                    // Runs until the app quits.
                    std::future::pending::<()>().await;
                }
                Err(e) => drop(started_tx.send(Err(e))),
            }
        });
    });
    started.recv().map_err(|_| "The panel server did not start".to_string())?
}

/// WebKitGTK has no microphone unless switched on, and denies permission
/// requests nobody answers (the RTA needs the microphone).
#[cfg(target_os = "linux")]
fn allow_microphone(window: &tauri::WebviewWindow) {
    let _ = window.with_webview(|webview| {
        use webkit2gtk::glib::prelude::*;
        use webkit2gtk::{PermissionRequestExt, SettingsExt, UserMediaPermissionRequest, WebViewExt};
        let view = webview.inner();
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_media_stream(true);
        }
        view.connect_permission_request(|_, request| {
            if request.downcast_ref::<UserMediaPermissionRequest>().is_some() {
                request.allow();
                true
            } else {
                false
            }
        });
    });
}

fn main() {
    tauri::Builder::default()
        .setup(|_app| {
            #[cfg(target_os = "linux")]
            if let Some(window) = _app.get_webview_window("main") {
                allow_microphone(&window);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![initial_url, standalone, connect])
        .run(tauri::generate_context!())
        .expect("DSP Panel could not start");
}

//! The window around the interface in `app/ui`. All the work is in
//! `boxolotl-core`; the machines themselves run in `boxolotl-vm` processes, so
//! they keep running when this app is closed.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use boxolotl_core::manager::Manager;
use boxolotl_core::{Error, update};
use serde_json::Value;
use std::sync::Once;
use tauri::{AppHandle, RunEvent, State};

/// The one door between the interface and the core.
#[tauri::command]
async fn rpc(
    app: AppHandle,
    m: State<'_, Manager>,
    host: Option<String>,
    method: String,
    params: Value,
) -> Result<Value, Error> {
    /// The interface works: a new version can stay.
    static SHOWN: Once = Once::new();
    let m = m.inner().clone();
    let replaced = host.is_none() && method == "app.finish_update";
    let r = tauri::async_runtime::spawn_blocking(move || {
        SHOWN.call_once(|| update::started(m.paths()));
        m.call_on(host.as_deref(), &method, params)
    })
    .await
    .map_err(|e| Error::new("internal", e.to_string()))?;
    if replaced && r.is_ok() {
        // The new version opens when this one has ended.
        app.exit(0);
    }
    r
}

fn main() {
    // An update asks a new version whether it runs on this Mac at all. Every
    // version has to answer that, see `install.sh`.
    if std::env::args().nth(1).as_deref() == Some("--check") {
        println!("Boxolotl {}", boxolotl_core::about::about().version);
        return;
    }
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            use tauri::Manager as _;
            app.manage(Manager::standard()?);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![rpc])
        .build(tauri::generate_context!())
        .expect("Boxolotl could not start");
    app.run(|app, event| {
        // Copies and downloads run in this process. Let them clean up.
        if let RunEvent::Exit = event {
            use tauri::Manager as _;
            if let Some(m) = app.try_state::<Manager>() {
                m.jobs().cancel_all();
            }
        }
    });
}

//! The window around the interface in `app/ui`. All the work is in
//! `boxolotl-core`; the machines themselves run in `boxolotl-vm` processes, so
//! they keep running when this app is closed.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use boxolotl_core::Error;
use boxolotl_core::manager::Manager;
use serde_json::Value;
use tauri::{RunEvent, State};

/// The one door between the interface and the core.
#[tauri::command]
async fn rpc(
    m: State<'_, Manager>,
    host: Option<String>,
    method: String,
    params: Value,
) -> Result<Value, Error> {
    let m = m.inner().clone();
    tauri::async_runtime::spawn_blocking(move || m.call_on(host.as_deref(), &method, params))
        .await
        .map_err(|e| Error::new("internal", e.to_string()))?
}

fn main() {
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

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ramveric_launcher::engine::{Action, Preference, Studio};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

#[tauri::command]
fn snapshot(st: State<'_, Studio>) -> Value {
    st.view()
}

#[tauri::command]
fn error_log(st: State<'_, Studio>) -> String {
    st.store.errors()
}

#[tauri::command]
fn pause(st: State<'_, Studio>) {
    st.pause()
}

#[tauri::command]
async fn configure(st: State<'_, Studio>, choice: Preference) -> Result<Value, String> {
    st.preference(choice).map_err(|error| {
        let message = error.to_string();
        st.store.record("Настройки", &message);
        message
    })?;
    Ok(st.view())
}

#[tauri::command]
async fn perform(
    app: AppHandle,
    st: State<'_, Studio>,
    id: String,
    action: Action,
) -> Result<Value, String> {
    let area = match &action {
        Action::Link { .. } | Action::Unlink => "Папка игры",
        Action::Deep | Action::Validate => "Проверка",
        Action::Check { .. } | Action::Transfer { .. } => "Загрузка",
        Action::Play => "Запуск",
        Action::Rollback => "Возврат к предыдущей версии",
        Action::ForgetKey => "Ключ доступа",
    };
    let on_exit = app.clone();
    let event = if matches!(action, Action::Transfer { .. }) {
        "transfer"
    } else {
        "verification"
    };
    st.perform(
        &id,
        action,
        |p| {
            let _ = app.emit(event, json!({"id":id,"progress":p}));
        },
        move |game, code| {
            if code != 0 {
                on_exit
                    .state::<Studio>()
                    .store
                    .record("Запуск", &format!("Игра завершилась с кодом {code}."));
            }
            let _ = on_exit.emit("game-exit", json!({"id":game,"code":code}));
        },
    )
    .await
    .map_err(|error| {
        let message = error.to_string();
        if message != "Проверка отменена." {
            st.store.record(area, &message);
        }
        message
    })
}

#[tauri::command]
async fn launcher_check() -> Result<Option<String>, String> {
    ramveric_launcher::updater::check().await
}

#[tauri::command]
async fn launcher_update(app: AppHandle, st: State<'_, Studio>, version: String) -> Result<(), String> {
    st.update_launcher(&version).await?;
    app.exit(0);
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let studio = Studio::new(app.path().app_config_dir()?, app.path().local_data_dir()?)?;
            app.manage(studio);
            if let Some(w) = app.get_webview_window("main") {
                if let Some(m) = w.current_monitor()? {
                    let area = m.work_area();
                    let logical = area.size.to_logical::<f64>(m.scale_factor());
                    let width = logical.width.min(1280.0);
                    let height = logical.height.min(720.0);
                    w.set_size(tauri::LogicalSize::new(width, height))?;
                    let origin = area.position.to_logical::<f64>(m.scale_factor());
                    w.set_position(tauri::LogicalPosition::new(
                        origin.x + (logical.width - width) / 2.0,
                        origin.y + (logical.height - height) / 2.0,
                    ))?;
                }
                w.show()?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            snapshot, perform, configure, pause, error_log, launcher_check, launcher_update
        ])
        .run(tauri::generate_context!())
        .expect("Не удалось открыть RAMVERIC Launcher");
}

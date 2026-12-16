// Лаунчер Fallen of the Wild: установка, докачка, обновление только изменённых файлов, запуск игры.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use fotw_core::{download, make_plan, Client, Installed, Manifest, Plan};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

const SERVER: &str = include_str!("../server.txt");
const SIGNING_PUB: &str = include_str!("../signing.pub");
const CHANNEL: &str = "alpha";

#[derive(Serialize, Deserialize, Default, Clone)]
struct Settings {
    install_dir: Option<String>,
    key: Option<String>,
    #[serde(default)]
    server: Option<String>,
}

#[derive(Default)]
struct App {
    stop: Arc<AtomicBool>,
    busy: AtomicBool,
    last: Mutex<Option<(Manifest, Plan)>>,
}

fn settings_path(app: &AppHandle) -> PathBuf {
    app.path().app_config_dir().unwrap_or_else(|_| ".".into()).join("settings.json")
}

fn load(app: &AppHandle) -> Settings {
    std::fs::read(settings_path(app))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn client(s: &Settings) -> Result<Client, String> {
    let key = s.key.clone().filter(|k| !k.trim().is_empty()).ok_or("KEY: нужен ключ доступа")?;
    let server = s.server.clone().unwrap_or_else(|| SERVER.trim().to_string());
    Client::new(&server, &key).map_err(|e| e.to_string())
}

fn root(s: &Settings) -> Result<PathBuf, String> {
    s.install_dir.clone().map(PathBuf::from).ok_or_else(|| "не выбрана папка игры".into())
}

#[derive(Serialize)]
struct Status {
    install_dir: Option<String>,
    default_dir: String,
    has_key: bool,
    installed: Option<String>,
}

#[tauri::command]
fn status(app: AppHandle) -> Status {
    let s = load(&app);
    let installed = s.install_dir.as_ref().and_then(|d| Installed::load(&PathBuf::from(d)).version);
    let default_dir = std::env::var("LOCALAPPDATA")
        .map(|p| format!("{p}\\Ramveric\\Fallen of the Wild"))
        .unwrap_or_else(|_| "C:\\Games\\Fallen of the Wild".into());
    Status {
        has_key: s.key.as_ref().map(|k| !k.is_empty()).unwrap_or(false),
        install_dir: s.install_dir,
        default_dir,
        installed,
    }
}

#[tauri::command]
fn save_settings(app: AppHandle, install_dir: Option<String>, key: Option<String>) -> Result<(), String> {
    let mut s = load(&app);
    if let Some(d) = install_dir {
        std::fs::create_dir_all(&d).map_err(|e| format!("не удалось создать папку: {e}"))?;
        s.install_dir = Some(d);
    }
    if let Some(k) = key {
        s.key = Some(k.trim().to_string());
    }
    let p = settings_path(&app);
    std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(p, serde_json::to_vec_pretty(&s).unwrap()).map_err(|e| e.to_string())
}

#[tauri::command]
fn free_space(dir: String) -> Option<u64> {
    let mut p = PathBuf::from(dir);
    loop {
        if p.exists() {
            return fs2::available_space(&p).ok();
        }
        if !p.pop() {
            return None;
        }
    }
}

#[derive(Serialize)]
struct Check {
    version: String,
    installed: Option<String>,
    total: u64,
    download_bytes: u64,
    files: usize,
    changed: usize,
    news: Vec<fotw_core::NewsItem>,
}

/// Сверяет установленную игру с манифестом. deep = пересчитать хэши всех файлов.
#[tauri::command]
async fn check(app: AppHandle, st: State<'_, App>, deep: bool) -> Result<Check, String> {
    let s = load(&app);
    let c = client(&s)?;
    let root = root(&s)?;
    let m = c.manifest(CHANNEL, SIGNING_PUB).await.map_err(|e| e.to_string())?;
    let total = m.total_size();
    let mut done = 0u64;
    let mut last = std::time::Instant::now();
    let a = app.clone();
    let plan = make_plan(&root, &m, deep, &mut |n| {
        done += n;
        if last.elapsed().as_millis() > 250 {
            let _ = a.emit("verify", (done, total));
            last = std::time::Instant::now();
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    let r = Check {
        version: m.version.clone(),
        installed: Installed::load(&root).version,
        total,
        download_bytes: plan.download_bytes,
        files: m.files.len(),
        changed: plan.download.len() + plan.remove.len(),
        news: m.news.clone(),
    };
    *st.last.lock().unwrap() = Some((m, plan));
    Ok(r)
}

/// Запускает скачивание по последнему плану; прогресс идёт событиями "progress", итог — "finished".
#[tauri::command]
fn start(app: AppHandle, st: State<'_, App>) -> Result<(), String> {
    let (m, plan) = st.last.lock().unwrap().clone().ok_or("сначала проверка обновлений")?;
    if st.busy.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    st.stop.store(false, Ordering::SeqCst);
    let s = load(&app);
    let c = client(&s)?;
    let root = root(&s)?;
    let stop = st.stop.clone();
    tauri::async_runtime::spawn(async move {
        let a = app.clone();
        let r = download(&c, &root, &m, &plan, stop, move |p| {
            let _ = a.emit("progress", p.clone());
        })
        .await;
        app.state::<App>().busy.store(false, Ordering::SeqCst);
        let _ = match r {
            Ok(true) => app.emit("finished", "done"),
            Ok(false) => app.emit("finished", "paused"),
            Err(e) => app.emit("finished", format!("error:{e}")),
        };
    });
    Ok(())
}

#[tauri::command]
fn pause(st: State<'_, App>) {
    st.stop.store(true, Ordering::SeqCst);
}

#[tauri::command]
fn play(app: AppHandle) -> Result<(), String> {
    let s = load(&app);
    let root = root(&s)?;
    let inst = Installed::load(&root);
    let exe = root.join(inst.exe.ok_or("игра ещё не установлена")?);
    let mut child = std::process::Command::new(&exe)
        .args(&inst.args)
        .current_dir(exe.parent().unwrap_or(&root))
        .spawn()
        .map_err(|e| format!("не удалось запустить игру: {e}"))?;
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.minimize();
    }
    // Если игра закрылась с ошибкой в первые секунды, возвращаем окно и показываем код.
    std::thread::spawn(move || {
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            match child.try_wait() {
                Ok(Some(code)) if !code.success() => {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.unminimize();
                        let _ = w.set_focus();
                    }
                    let _ = app.emit("game_exit", code.code().unwrap_or(-1));
                    return;
                }
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => {}
            }
        }
    });
    Ok(())
}

#[tauri::command]
fn open_dir(app: AppHandle) -> Result<(), String> {
    let d = root(&load(&app))?;
    std::process::Command::new("explorer").arg(d).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

fn main() {
    tauri::Builder::default()
        // Второй запуск не открывает новое окно, а показывает уже открытое.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(App::default())
        .invoke_handler(tauri::generate_handler![
            status, save_settings, free_space, check, start, pause, play, open_dir
        ])
        .run(tauri::generate_context!())
        .expect("не удалось запустить лаунчер");
}

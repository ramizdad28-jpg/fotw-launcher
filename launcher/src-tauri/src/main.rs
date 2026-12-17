// Лаунчер Fallen of the Wild: установка, докачка, обновление только изменённых файлов,
// запуск игры и само-обновление лаунчера.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod reports;

use fotw_core::{download, make_plan, newer, Client, Installed, LauncherRelease, Manifest, Plan};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

const SERVER: &str = include_str!("../server.txt");
const SIGNING_PUB: &str = include_str!("../signing.pub");
const LAUNCHER_PUB: &str = include_str!("../launcher.pub");
const LATEST_URL: &str = "https://github.com/ramizdad28-jpg/fotw-launcher/releases/latest/download/latest.json";
const CHANNEL: &str = "alpha";
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone)]
struct Settings {
    install_dir: Option<String>,
    key: Option<String>,
    #[serde(default)]
    server: Option<String>,
    #[serde(default = "yes")]
    minimize_on_play: bool,
    #[serde(default = "yes")]
    auto_update: bool,
    #[serde(default = "yes")]
    snow: bool,
    #[serde(default = "yes")]
    send_reports: bool,
    /// Лимит скорости в МБ/с, 0 — без лимита.
    #[serde(default)]
    limit_mbps: u32,
    /// Время последнего запуска игры, мс от 1970 года.
    #[serde(default)]
    last_played: Option<u64>,
}

impl Default for Settings {
    fn default() -> Self {
        serde_json::from_str("{}").unwrap()
    }
}

#[derive(Default)]
struct App {
    stop: Arc<AtomicBool>,
    busy: AtomicBool,
    limit: Arc<AtomicU64>,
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

fn store(app: &AppHandle, s: &Settings) -> Result<(), String> {
    let p = settings_path(app);
    std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(p, serde_json::to_vec_pretty(s).unwrap()).map_err(|e| e.to_string())
}

fn client(s: &Settings, limit: &Arc<AtomicU64>) -> Result<Client, String> {
    let key = s.key.clone().filter(|k| !k.trim().is_empty()).ok_or("KEY: нужен ключ доступа")?;
    let server = s.server.clone().unwrap_or_else(|| SERVER.trim().to_string());
    let mut c = Client::new(&server, &key).map_err(|e| e.to_string())?;
    c.limit = limit.clone();
    Ok(c)
}

fn root(s: &Settings) -> Result<PathBuf, String> {
    s.install_dir.clone().map(PathBuf::from).ok_or_else(|| "не выбрана папка игры".into())
}

#[derive(Serialize)]
struct Status {
    install_dir: Option<String>,
    default_dir: String,
    has_key: bool,
    key_tail: String,
    installed: Option<String>,
    size: u64,
    last_played: Option<u64>,
    minimize_on_play: bool,
    auto_update: bool,
    snow: bool,
    send_reports: bool,
    limit_mbps: u32,
    launcher: &'static str,
    busy: bool,
}

#[tauri::command]
fn status(app: AppHandle, st: State<'_, App>) -> Status {
    let s = load(&app);
    let inst = s.install_dir.as_ref().map(|d| Installed::load(&PathBuf::from(d))).unwrap_or_default();
    let default_dir = std::env::var("LOCALAPPDATA")
        .map(|p| format!("{p}\\Ramveric\\Fallen of the Wild"))
        .unwrap_or_else(|_| "C:\\Games\\Fallen of the Wild".into());
    let key = s.key.clone().unwrap_or_default();
    let tail: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    Status {
        has_key: !key.is_empty(),
        key_tail: tail,
        install_dir: s.install_dir,
        default_dir,
        installed: inst.version,
        size: inst.files.values().map(|f| f.size).sum(),
        last_played: s.last_played,
        minimize_on_play: s.minimize_on_play,
        auto_update: s.auto_update,
        snow: s.snow,
        send_reports: s.send_reports,
        limit_mbps: s.limit_mbps,
        launcher: VERSION,
        busy: st.busy.load(Ordering::SeqCst),
    }
}

#[derive(Deserialize)]
struct Change {
    install_dir: Option<String>,
    key: Option<String>,
    minimize_on_play: Option<bool>,
    auto_update: Option<bool>,
    snow: Option<bool>,
    send_reports: Option<bool>,
    limit_mbps: Option<u32>,
}

#[tauri::command]
fn save_settings(app: AppHandle, st: State<'_, App>, change: Change) -> Result<(), String> {
    let mut s = load(&app);
    if let Some(d) = change.install_dir {
        if st.busy.load(Ordering::SeqCst) {
            return Err("дождись конца скачивания или нажми паузу".into());
        }
        std::fs::create_dir_all(&d).map_err(|e| format!("не удалось создать папку: {e}"))?;
        s.install_dir = Some(d);
        *st.last.lock().unwrap() = None;
    }
    if let Some(k) = change.key {
        s.key = Some(k.trim().to_string());
    }
    if let Some(v) = change.minimize_on_play {
        s.minimize_on_play = v;
    }
    if let Some(v) = change.auto_update {
        s.auto_update = v;
    }
    if let Some(v) = change.snow {
        s.snow = v;
    }
    if let Some(v) = change.send_reports {
        s.send_reports = v;
    }
    if let Some(v) = change.limit_mbps {
        s.limit_mbps = v;
        st.limit.store(v as u64 * 1_000_000, Ordering::Relaxed);
    }
    store(&app, &s)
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
    if st.busy.load(Ordering::SeqCst) {
        return Err("BUSY".into());
    }
    let s = load(&app);
    let c = client(&s, &st.limit)?;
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
    st.limit.store(s.limit_mbps as u64 * 1_000_000, Ordering::Relaxed);
    let (c, root) = match (client(&s, &st.limit), root(&s)) {
        (Ok(c), Ok(r)) => (c, r),
        (Err(e), _) | (_, Err(e)) => {
            st.busy.store(false, Ordering::SeqCst);
            return Err(e);
        }
    };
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
fn uninstall(app: AppHandle, st: State<'_, App>) -> Result<u64, String> {
    if st.busy.load(Ordering::SeqCst) {
        return Err("сначала останови скачивание".into());
    }
    let r = root(&load(&app))?;
    *st.last.lock().unwrap() = None;
    fotw_core::uninstall(&r).map_err(|e| e.to_string())
}

#[tauri::command]
fn play(app: AppHandle) -> Result<(), String> {
    let mut s = load(&app);
    let root = root(&s)?;
    let inst = Installed::load(&root);
    let exe = root.join(inst.exe.ok_or("игра ещё не установлена")?);
    let mut child = std::process::Command::new(&exe)
        .args(&inst.args)
        .current_dir(exe.parent().unwrap_or(&root))
        .spawn()
        .map_err(|e| format!("не удалось запустить игру: {e}"))?;
    s.last_played = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64);
    let _ = store(&app, &s);
    if s.minimize_on_play {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.minimize();
        }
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

/// Скриншоты, пришедшие с игрой: папка LauncherMedia в папке игры (jpg/png/webp, до 12 штук).
#[tauri::command]
fn shots(app: AppHandle) -> Vec<String> {
    use fotw_core::B64Engine;
    let Ok(r) = root(&load(&app)) else { return vec![] };
    let mut files: Vec<PathBuf> = std::fs::read_dir(r.join("LauncherMedia"))
        .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            let ext = p.extension()?.to_string_lossy().to_lowercase();
            let mime = match ext.as_str() {
                "jpg" | "jpeg" => "image/jpeg",
                "png" => "image/png",
                "webp" => "image/webp",
                _ => return None,
            };
            let b = std::fs::read(&p).ok()?;
            (b.len() < 8_000_000).then(|| format!("data:{mime};base64,{}", fotw_core::B64.encode(b)))
        })
        .take(12)
        .collect()
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("неверная ссылка".into());
    }
    std::process::Command::new("explorer").arg(url).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

fn launcher_key() -> Option<&'static str> {
    let k = LAUNCHER_PUB.trim();
    (k.len() == 44 && k.ends_with('=')).then_some(k)
}

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("fotw-launcher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())
}

async fn latest() -> Result<LauncherRelease, String> {
    let r = http()?
        .get(LATEST_URL)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("GitHub ответил {}", r.status()));
    }
    r.json().await.map_err(|e| e.to_string())
}

/// Есть ли новая версия лаунчера. None — нет или проверка выключена.
#[tauri::command]
async fn launcher_check() -> Result<Option<LauncherRelease>, String> {
    if launcher_key().is_none() {
        return Ok(None);
    }
    let rel = latest().await?;
    Ok(newer(&rel.version, VERSION).then_some(rel))
}

/// Скачивает новый установщик, проверяет подпись, ставит его тихо и перезапускает лаунчер.
#[tauri::command]
async fn launcher_update(app: AppHandle, st: State<'_, App>) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    if st.busy.load(Ordering::SeqCst) {
        return Err("сначала дождись конца скачивания игры или нажми паузу".into());
    }
    let key = launcher_key().ok_or("обновление лаунчера не настроено")?;
    let rel = latest().await?;
    if !rel.url.starts_with("https://github.com/ramizdad28-jpg/fotw-launcher/releases/download/") {
        return Err("подозрительный адрес обновления, отменяю".into());
    }
    let data = http()?
        .get(&rel.url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    let sha: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if sha != rel.sha256 {
        return Err("установщик пришёл повреждённым, попробуй ещё раз".into());
    }
    fotw_core::verify(key, &data, &rel.sig)
        .map_err(|_| "подпись обновления не сходится, ставить не буду".to_string())?;
    let setup = std::env::temp_dir().join(format!("FOTW-Launcher-Setup-{}.exe", rel.version));
    std::fs::write(&setup, &data).map_err(|e| e.to_string())?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    // Тихая установка поверх после закрытия лаунчера, затем снова открываем его.
    let script = format!(
        "Start-Sleep -Seconds 2; Start-Process -Wait -FilePath '{}' -ArgumentList '/S'; Start-Process -FilePath '{}'",
        setup.display().to_string().replace('\'', "''"),
        me.display().to_string().replace('\'', "''")
    );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .spawn()
            .map_err(|e| format!("не удалось запустить установщик: {e}"))?;
    }
    #[cfg(not(windows))]
    let _ = script;
    app.exit(0);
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
        .setup(|app| {
            // Раз в минуту ищем новые отчёты F9 и отправляем до 3 штук.
            let h = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    let s = load(&h);
                    if !s.send_reports {
                        continue;
                    }
                    let (Ok(c), Ok(r)) = (client(&s, &Arc::new(AtomicU64::new(0))), root(&s)) else { continue };
                    if let Ok(n) = reports::send_new(&c, &r, 3).await {
                        if n > 0 {
                            let _ = h.emit("reports_sent", n);
                        }
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            status, save_settings, free_space, check, start, pause, uninstall, play, open_dir, shots,
            open_url, launcher_check, launcher_update
        ])
        .run(tauri::generate_context!())
        .expect("не удалось запустить лаунчер");
}

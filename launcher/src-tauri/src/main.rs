// Лаунчер Fallen of the Wild: установка, докачка, обновление только изменённых файлов,
// запуск игры и само-обновление лаунчера.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod reports;

use fotw_core::{download, make_plan, newer, Client, Installed, LauncherRelease, Manifest, Plan};
mod vault;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};

const SERVER: &str = include_str!("../server.txt");
const SIGNING_PUB: &str = fotw_core::ALPHA_NEXT;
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
    #[serde(default, rename = "reports_opt_in_v2")]
    send_reports: bool,
    /// Лимит скорости в МБ/с, 0 — без лимита.
    #[serde(default)]
    limit_mbps: u32,
    #[serde(default)]
    direct: bool,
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

fn read_key(s: &Settings) -> Result<String, String> {
    match s.key.as_deref() {
        None | Some("") => Ok(String::new()),
        Some(k) if k.starts_with("dpapi:") => vault::open(k),
        Some(k) => Ok(k.to_owned()),
    }
}

fn store(app: &AppHandle, s: &Settings) -> Result<(), String> {
    let p = settings_path(app);
    std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
    use std::io::Write;
    let mut encoded = serde_json::to_value(s).map_err(|e| e.to_string())?;
    if let Some(k) = s.key.as_deref().filter(|v| !v.is_empty() && !v.starts_with("dpapi:")) {
        encoded["key"] = vault::seal(k)?.into();
    }
    encoded["server"] = serde_json::Value::Null;
    let mut tmp = tempfile::NamedTempFile::new_in(p.parent().unwrap()).map_err(|e| e.to_string())?;
    tmp.write_all(&serde_json::to_vec_pretty(&encoded).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    tmp.persist(&p).map_err(|e| e.to_string())?;
    Ok(())
}

fn client(s: &Settings, limit: &Arc<AtomicU64>) -> Result<Client, String> {
    let key = Some(read_key(s)?).filter(|k| !k.trim().is_empty()).ok_or("KEY: нужен ключ доступа")?;
    let server = SERVER.trim().to_owned();
    let mut c = Client::new(&server, &key).map_err(|e| e.to_string())?;
    c.direct = s.direct;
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
    direct: bool,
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
    let key = read_key(&s).unwrap_or_default();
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
        direct: s.direct,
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
    direct: Option<bool>,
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
    if let Some(v) = change.direct { s.direct = v; }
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
async fn play(app: AppHandle) -> Result<(), String> {
    let mut s = load(&app);
    let root = root(&s)?;
    let inst = Installed::load(&root);
    let relative = inst.exe.as_deref().ok_or("игра ещё не установлена")?;
    fotw_core::check_rel_path(relative).map_err(|e| e.to_string())?;
    if !relative.to_ascii_lowercase().ends_with(".exe") || fotw_core::is_user_data(relative) { return Err("Проверь файлы игры".into()); }
    let entry = inst.files.get(relative).ok_or("Сначала выполни проверку игры")?;
    let exe = root.join(relative);
    if !exe.canonicalize().map_err(|e| e.to_string())?.starts_with(root.canonicalize().map_err(|e| e.to_string())?) { return Err("Файл вне папки игры".into()); }
    let hash = fotw_core::hash_file(&exe, &mut |_| {}).await.map_err(|e| e.to_string())?;
    if hash != entry.sha256 { return Err("Файл игры изменился. Выполни проверку файлов.".into()); }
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

/// Скачивает новый установщик, проверяет подпись, открывает установщик.
#[tauri::command]
async fn launcher_update(app: AppHandle, st: State<'_, App>) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    if st.busy.load(Ordering::SeqCst) {
        return Err("сначала дождись конца скачивания игры или нажми паузу".into());
    }
    let key = launcher_key().ok_or("обновление лаунчера не настроено")?;
    let rel = latest().await?;
    if !newer(&rel.version, VERSION) || rel.version.split('.').count() != 3 || !rel.version.split('.').all(|p| p.parse::<u32>().is_ok_and(|n| n.to_string() == p)) || rel.url != format!("https://github.com/ramizdad28-jpg/fotw-launcher/releases/download/v{}/FOTW-Launcher-Setup.exe", rel.version) {
        return Err("подозрительный адрес обновления, отменяю".into());
    }
    fotw_core::verify(key, format!("{}\n{}\n{}", rel.version, rel.url, rel.sha256).as_bytes(), &rel.metadata_sig)
        .map_err(|_| "Подпись версии обновления не совпала".to_owned())?;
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
    use std::io::Write;
    let mut tmp = tempfile::Builder::new().prefix("verified-").suffix(".exe").tempfile()
        .map_err(|e| e.to_string())?;
    tmp.write_all(&data).map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    let (_, setup) = tmp.keep().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Hold a read-only share until Windows has opened the verified executable.
        let mut locked = std::fs::OpenOptions::new().read(true).share_mode(1).open(&setup)
            .map_err(|e| e.to_string())?;
        let mut saved = Vec::new();
        std::io::Read::read_to_end(&mut locked, &mut saved).map_err(|e| e.to_string())?;
        if saved.as_slice() != data.as_ref() { return Err("Установщик изменён".into()); }
        std::process::Command::new(&setup).spawn().map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    return Err("Требуется Windows".into());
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
            let previous = load(app.handle());
            if previous.key.as_deref().is_some_and(|k| !k.is_empty() && !k.starts_with("dpapi:")) {
                // Atomic migration. Failure leaves the existing login untouched.
                if store(app.handle(), &previous).is_err() { eprintln!("Не удалось зашифровать старые настройки"); }
            }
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

#[cfg(test)]
#[test]
fn legacy_reports_need_explicit_opt_in() {
    let s: Settings = serde_json::from_str(r#"{"send_reports":true,"key":"player","install_dir":"games"}"#).unwrap();
    assert!(!s.send_reports);
    assert_eq!(read_key(&s).unwrap(),"player");
    assert_eq!(s.install_dir.as_deref(),Some("games"));
}

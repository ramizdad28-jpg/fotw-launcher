//! fotw-publish: выкладывает сборку игры в Cloudflare R2 и управляет ключами игроков.
//!
//!   fotw-publish keygen                       создать ключ подписи (один раз)
//!   fotw-publish upload <папка> --version 0.0.3 --exe FallenOfTheWild.exe [--news "текст"] [--channel alpha]
//!   fotw-publish add-key <имя>                выдать игроку личный ключ доступа
//!   fotw-publish revoke-key <имя>             отозвать ключ
//!   fotw-publish keys                         список ключей
//!   fotw-publish gc [--channels alpha]        удалить старые файлы, не нужные текущей версии
//!
//! Настройки берутся из publish.toml рядом с программой (см. README).

use anyhow::{anyhow, bail, Context, Result};
use fotw_core::{hash_file, seal, Envelope, FileEntry, Manifest, NewsItem, STATE_DIR};
use rand_core::RngCore;
use s3::{creds::Credentials, Bucket, Region};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod bonfire;
mod menu;

#[derive(Deserialize)]
struct Config {
    account_id: String,
    access_key_id: String,
    secret_access_key: String,
    #[serde(default = "default_bucket")]
    bucket: String,
    #[serde(default = "default_key_file")]
    signing_key_file: String,
}
fn default_bucket() -> String {
    "fotw-builds".into()
}
fn default_key_file() -> String {
    "signing.key".into()
}

#[derive(Serialize, Deserialize, Default)]
struct Keys {
    keys: BTreeMap<String, KeyInfo>,
}
#[derive(Serialize, Deserialize)]
struct KeyInfo {
    name: String,
    created: String,
    #[serde(default)]
    revoked: bool,
}

const KEYS_PATH: &str = "_admin/keys.json";

fn here() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| ".".into())
}

fn find(name: &str) -> PathBuf {
    let cwd = PathBuf::from(name);
    if cwd.exists() {
        cwd
    } else {
        here().join(name)
    }
}

fn load_config() -> Result<Config> {
    let p = find("publish.toml");
    let s = std::fs::read_to_string(&p)
        .with_context(|| format!("нет файла настроек {} (см. README)", p.display()))?;
    Ok(toml::from_str(&s)?)
}

fn bucket(c: &Config) -> Result<Box<Bucket>> {
    let creds = Credentials::new(Some(&c.access_key_id), Some(&c.secret_access_key), None, None, None)?;
    let mut b = Bucket::new(&c.bucket, Region::R2 { account_id: c.account_id.clone() }, creds)?.with_path_style();
    b.set_request_timeout(Some(std::time::Duration::from_secs(600)));
    Ok(b)
}

fn today() -> String {
    // Дата без внешних библиотек: дни от эпохи -> гражданская дата.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let z = secs / 86400 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("Ошибка: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") => keygen(),
        Some("upload") => upload(&args).await,
        Some("bonfire-add") => bonfire::add(args.get(1).ok_or(anyhow!("укажи имя"))?, args.iter().any(|a| a == "--admin")).await,
        Some("bonfire-revoke") => bonfire::revoke(args.get(1).ok_or(anyhow!("укажи имя"))?).await,
        Some("bonfire-keys") => bonfire::list().await,
        Some("add-key") => add_key(args.get(1).ok_or(anyhow!("укажи имя игрока"))?).await,
        Some("revoke-key") => revoke_key(args.get(1).ok_or(anyhow!("укажи имя игрока"))?).await,
        Some("keys") => list_keys().await,
        Some("reports") => reports(&args).await,
        Some("keygen-launcher") => {
            let (sk, pk) = fotw_core::generate_key();
            println!("Секрет для GitHub (Settings → Secrets and variables → Actions → New secret, имя LAUNCHER_SIGNING_KEY):\n{sk}\n");
            println!("Открытый ключ (пришли его, он безопасный):\n{pk}");
            Ok(())
        }
        Some("sign-launcher") => sign_launcher(&args),
        Some("version") | Some("--version") => {
            println!("fotw-publish {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("news") => set_news(args.get(1).ok_or(anyhow!("укажи текст"))?).await,
        Some("help") | Some("--help") => {
            println!("{}", include_str!("usage.txt"));
            Ok(())
        }
        Some("gc") => gc(arg(&args, "--channels").unwrap_or_else(|| "alpha".into())).await,
        None => menu::run().await,
        _ => {
            println!("{}", include_str!("usage.txt"));
            Ok(())
        }
    }
}

fn keygen() -> Result<()> {
    let p = find("signing.key");
    if p.exists() {
        bail!("{} уже есть. Не перезаписываю: старые лаунчеры перестанут принимать обновления.", p.display());
    }
    let (sk, pk) = fotw_core::generate_key();
    std::fs::write(&p, &sk)?;
    println!("Ключ подписи сохранён в {}. Храни его в секрете и сделай резервную копию.", p.display());
    println!("Открытый ключ (вставь в launcher/src-tauri/signing.pub в репозитории):\n{pk}");
    Ok(())
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if e.file_type()?.is_dir() {
            if name != STATE_DIR {
                walk(root, &p, out)?;
            }
        } else if !name.ends_with(".pdb") && !name.ends_with(".fotwpart") {
            out.push(p);
        }
    }
    Ok(())
}

async fn upload(args: &[String]) -> Result<()> {
    let dir = PathBuf::from(args.get(1).ok_or(anyhow!("укажи папку сборки"))?);
    let version = arg(args, "--version").ok_or(anyhow!("укажи --version"))?;
    let exe = arg(args, "--exe").ok_or(anyhow!("укажи --exe (путь к .exe игры внутри папки)"))?;
    let channel = arg(args, "--channel").unwrap_or_else(|| "alpha".into());
    let cfg = load_config()?;
    let secret = std::fs::read_to_string(find(&cfg.signing_key_file))
        .context("нет signing.key: сначала выполни `fotw-publish keygen`")?;
    let b = bucket(&cfg)?;

    let mut paths = vec![];
    walk(&dir, &dir, &mut paths)?;
    paths.sort();
    // Сохранения, настройки и логи из папки сборки на сервер не попадают.
    let skipped = paths
        .iter()
        .filter(|p| fotw_core::is_user_data(&p.strip_prefix(&dir).unwrap_or(p).to_string_lossy().replace('\\', "/")))
        .count();
    if skipped > 0 {
        println!("Пропускаю {skipped} личных файлов из папок Saved (сохранения, настройки, логи): игрокам они не нужны.");
    }
    paths.retain(|p| !fotw_core::is_user_data(&p.strip_prefix(&dir).unwrap_or(p).to_string_lossy().replace('\\', "/")));
    let total: u64 = paths.iter().map(|p| p.metadata().map(|m| m.len()).unwrap_or(0)).sum();
    println!("Файлов: {}, всего {:.2} ГБ. Считаю хэши…", paths.len(), total as f64 / 1e9);

    let mut files = vec![];
    for p in &paths {
        let rel = p.strip_prefix(&dir)?.to_string_lossy().replace('\\', "/");
        let size = p.metadata()?.len();
        let sha = hash_file(p, &mut |_| {}).await?;
        files.push(FileEntry { path: rel, size, sha256: sha });
    }
    let exe = exe.replace('\\', "/");
    if !files.iter().any(|f| f.path == exe) {
        bail!("в папке нет {exe}");
    }

    let mut sent = 0u64;
    let mut seen = std::collections::HashSet::new();
    for (p, f) in paths.iter().zip(&files) {
        if !seen.insert(f.sha256.clone()) {
            continue;
        }
        let key = format!("objects/{}", f.sha256);
        if let Ok((h, 200)) = b.head_object(&key).await {
            if h.content_length == Some(f.size as i64) {
                continue;
            }
        }
        println!("Загружаю {} ({:.1} МБ)", f.path, f.size as f64 / 1e6);
        upload_object(&b, p, &key, f.size).await?;
        sent += f.size;
    }

    let mpath = format!("channels/{channel}/manifest");
    let mut news: Vec<NewsItem> = vec![];
    if let Ok(r) = b.get_object(&mpath).await {
        if r.status_code() == 200 {
            if let Ok(env) = serde_json::from_slice::<Envelope>(r.bytes()) {
                if let Ok(bytes) = base64_decode(&env.m) {
                    if let Ok(old) = serde_json::from_slice::<Manifest>(&bytes) {
                        news = old.news;
                    }
                }
            }
        }
    }
    if let Some(text) = arg(args, "--news") {
        news.insert(0, NewsItem { date: today(), version: version.clone(), text });
    }
    news.truncate(100);
    let m = Manifest {
        version: version.clone(),
        channel: channel.clone(),
        created: today(),
        exe,
        args: vec![],
        news,
        files,
    };
    let env = seal(&secret, &m)?;
    let r = b
        .put_object_with_content_type(&mpath, &serde_json::to_vec(&env)?, "application/json")
        .await?;
    if r.status_code() != 200 {
        bail!("не удалось записать манифест: {}", r.status_code());
    }
    println!(
        "Готово: версия {version} в канале {channel}. Загружено {:.2} ГБ, остальное уже было на сервере.",
        sent as f64 / 1e9
    );
    Ok(())
}

fn base64_decode(s: &str) -> Result<Vec<u8>> {
    use fotw_core::B64Engine;
    Ok(fotw_core::B64.decode(s)?)
}

async fn load_keys(b: &Bucket) -> Result<Keys> {
    match b.get_object(KEYS_PATH).await {
        Ok(r) if r.status_code() == 200 => Ok(serde_json::from_slice(r.bytes())?),
        _ => Ok(Keys::default()),
    }
}

async fn save_keys(b: &Bucket, k: &Keys) -> Result<()> {
    let r = b
        .put_object_with_content_type(KEYS_PATH, &serde_json::to_vec_pretty(k)?, "application/json")
        .await?;
    if r.status_code() != 200 {
        bail!("не удалось сохранить ключи: {}", r.status_code());
    }
    Ok(())
}

async fn add_key(name: &str) -> Result<()> {
    let b = bucket(&load_config()?)?;
    let mut k = load_keys(&b).await?;
    if k.keys.values().any(|v| v.name == name && !v.revoked) {
        bail!("у {name} уже есть действующий ключ. Сначала revoke-key {name}.");
    }
    let mut raw = [0u8; 24];
    rand_core::OsRng.fill_bytes(&mut raw);
    let token = format!("fotw-{}", hex::encode(raw));
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    k.keys.insert(hash, KeyInfo { name: name.into(), created: today(), revoked: false });
    save_keys(&b, &k).await?;
    println!("Ключ для {name} (показывается один раз, передай лично):\n{token}");
    Ok(())
}

async fn revoke_key(name: &str) -> Result<()> {
    let b = bucket(&load_config()?)?;
    let mut k = load_keys(&b).await?;
    let mut n = 0;
    for v in k.keys.values_mut().filter(|v| v.name == name && !v.revoked) {
        v.revoked = true;
        n += 1;
    }
    if n == 0 {
        bail!("действующих ключей у {name} нет");
    }
    save_keys(&b, &k).await?;
    println!("Ключ {name} отозван. Через минуту он перестанет работать.");
    Ok(())
}

async fn list_keys() -> Result<()> {
    let b = bucket(&load_config()?)?;
    for v in load_keys(&b).await?.keys.values() {
        println!("{:<20} {}  {}", v.name, v.created, if v.revoked { "отозван" } else { "действует" });
    }
    Ok(())
}

/// Удаляет из R2 файлы, на которые не ссылается ни один манифест из --channels (через запятую).
async fn gc(channels: String) -> Result<()> {
    let b = bucket(&load_config()?)?;
    let pk_less = std::collections::HashSet::<String>::new();
    let mut keep = pk_less;
    for ch in channels.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let r = b.get_object(format!("channels/{ch}/manifest")).await?;
        if r.status_code() != 200 {
            bail!("нет манифеста канала {ch}: ничего не удаляю");
        }
        let env: Envelope = serde_json::from_slice(r.bytes())?;
        let m: Manifest = serde_json::from_slice(&base64_decode(&env.m)?)?;
        keep.extend(m.files.into_iter().map(|f| format!("objects/{}", f.sha256)));
    }
    let mut freed = 0u64;
    let mut n = 0;
    for page in b.list("objects/".into(), None).await? {
        for o in page.contents {
            if !keep.contains(&o.key) {
                b.delete_object(&o.key).await?;
                freed += o.size;
                n += 1;
            }
        }
    }
    println!("Удалено старых файлов: {n}, освобождено {:.2} ГБ.", freed as f64 / 1e9);
    Ok(())
}

const PART: u64 = 64 * 1024 * 1024;
const TRIES: u32 = 12;

/// Повторяет сетевую операцию с нарастающей паузой.
async fn retry<T, F, Fut>(what: &str, mut f: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut wait = 2u64;
    for i in 1..=TRIES {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) if i < TRIES => {
                println!("  {what}: {e:#}. Повтор {i}/{} через {wait} с…", TRIES - 1);
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                wait = (wait * 2).min(60);
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

#[derive(Serialize, Deserialize, Default)]
struct UploadState {
    upload_id: String,
    parts: BTreeMap<u32, String>,
}

async fn read_at(p: &Path, off: u64, len: u64) -> Result<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut f = tokio::fs::File::open(p).await?;
    f.seek(std::io::SeekFrom::Start(off)).await?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Загружает файл в R2: маленький одним запросом, большой частями по 64 МБ.
/// Каждая часть повторяется при обрыве, а после перезапуска программы
/// загрузка продолжается с последней готовой части.
async fn upload_object(b: &Bucket, p: &Path, key: &str, size: u64) -> Result<()> {
    if size <= PART {
        let data = tokio::fs::read(p).await?;
        return retry("загрузка", || async {
            let r = b.put_object(key, &data).await?;
            if r.status_code() != 200 {
                bail!("R2 ответил {}", r.status_code());
            }
            Ok(())
        })
        .await;
    }
    let dir = here().join(".uploads");
    std::fs::create_dir_all(&dir)?;
    let state_path = dir.join(format!("{}.json", key.replace('/', "_")));
    let mut st: UploadState = std::fs::read(&state_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if !st.upload_id.is_empty() {
        println!("  Продолжаю прошлую загрузку: готово частей {}.", st.parts.len());
    }
    let n = size.div_ceil(PART) as u32;
    for attempt in 0..2 {
        if st.upload_id.is_empty() {
            st = UploadState::default();
            st.upload_id = retry("начало загрузки", || async {
                Ok(b.initiate_multipart_upload(key, "application/octet-stream").await?.upload_id)
            })
            .await?;
            std::fs::write(&state_path, serde_json::to_vec(&st)?)?;
        }
        let mut expired = false;
        for num in 1..=n {
            if st.parts.contains_key(&num) {
                continue;
            }
            let off = (num as u64 - 1) * PART;
            let data = read_at(p, off, PART.min(size - off)).await?;
            let id = st.upload_id.clone();
            let r = retry(&format!("часть {num}/{n}"), || async {
                Ok(b.put_multipart_chunk(data.clone(), key, num, &id, "application/octet-stream").await?)
            })
            .await;
            match r {
                Ok(part) => {
                    st.parts.insert(num, part.etag);
                    std::fs::write(&state_path, serde_json::to_vec(&st)?)?;
                    println!("  часть {num}/{n} готова");
                }
                Err(e) if attempt == 0 && format!("{e:#}").contains("NoSuchUpload") => {
                    expired = true;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if expired {
            println!("  Прошлая загрузка устарела, начинаю этот файл заново.");
            st.upload_id.clear();
            continue;
        }
        let parts: Vec<s3::serde_types::Part> = st
            .parts
            .iter()
            .map(|(k, v)| s3::serde_types::Part { part_number: *k, etag: v.clone() })
            .collect();
        let id = st.upload_id.clone();
        retry("сборка файла", || async {
            let r = b.complete_multipart_upload(key, &id, parts.clone()).await?;
            if r.status_code() != 200 {
                bail!("R2 ответил {}", r.status_code());
            }
            Ok(())
        })
        .await?;
        let _ = std::fs::remove_file(&state_path);
        return Ok(());
    }
    bail!("не удалось загрузить {key}")
}

/// Для сборки на GitHub: подписывает установщик лаунчера и пишет latest.json рядом.
fn sign_launcher(args: &[String]) -> Result<()> {
    let file = PathBuf::from(args.get(1).ok_or(anyhow!("укажи установщик"))?);
    let version = args.get(2).ok_or(anyhow!("укажи версию"))?.trim_start_matches('v').to_string();
    let url = args.get(3).ok_or(anyhow!("укажи адрес установщика"))?.clone();
    let key = std::env::var("LAUNCHER_SIGNING_KEY").context("нет LAUNCHER_SIGNING_KEY")?;
    let data = std::fs::read(&file)?;
    let rel = fotw_core::LauncherRelease {
        version,
        url,
        sha256: hex::encode(Sha256::digest(&data)),
        sig: fotw_core::sign(&key, &data)?,
        notes: arg(args, "--notes").unwrap_or_default(),
    };
    if let Some(pf) = arg(args, "--pub") {
        let pk = std::fs::read_to_string(pf)?;
        fotw_core::verify(pk.trim(), &data, &rel.sig)
            .map_err(|_| anyhow!("секрет LAUNCHER_SIGNING_KEY не подходит к launcher.pub"))?;
    }
    let out = file.with_file_name("latest.json");
    std::fs::write(&out, serde_json::to_vec_pretty(&rel)?)?;
    println!("Записан {}", out.display());
    Ok(())
}

/// Скачивает отчёты F9 в папку BugReports рядом с программой и удаляет их с сервера.
async fn reports(args: &[String]) -> Result<()> {
    let b = bucket(&load_config()?)?;
    let keep = args.iter().any(|a| a == "--keep");
    let out = here().join("BugReports");
    let mut n = 0;
    let mut reps = std::collections::BTreeSet::new();
    for page in b.list("reports/".into(), None).await? {
        for o in page.contents {
            let rel = o.key.trim_start_matches("reports/");
            if rel.split('/').any(|p| p.is_empty() || p == "..") {
                continue;
            }
            let dest = out.join(rel);
            std::fs::create_dir_all(dest.parent().unwrap())?;
            let r = retry("скачивание", || async {
                let r = b.get_object(&o.key).await?;
                if r.status_code() != 200 {
                    bail!("R2 ответил {}", r.status_code());
                }
                Ok(r.bytes().to_vec())
            })
            .await?;
            std::fs::write(&dest, r)?;
            if !keep {
                b.delete_object(&o.key).await?;
            }
            if let Some(d) = Path::new(rel).parent() {
                reps.insert(d.to_path_buf());
            }
            n += 1;
        }
    }
    if n == 0 {
        println!("Новых отчётов нет.");
    } else {
        println!("Скачано отчётов: {} ({} файлов) в {}", reps.len(), n, out.display());
        for r in &reps {
            println!("  {}", r.display());
        }
    }
    Ok(())
}

async fn current_manifest(b: &Bucket, channel: &str) -> Result<Option<Manifest>> {
    let r = b.get_object(format!("channels/{channel}/manifest")).await?;
    if r.status_code() != 200 {
        return Ok(None);
    }
    let env: Envelope = serde_json::from_slice(r.bytes())?;
    Ok(Some(serde_json::from_slice(&base64_decode(&env.m)?)?))
}

/// Меняет текст новости текущей версии и заново подписывает манифест.
async fn set_news(text: &str) -> Result<()> {
    let cfg = load_config()?;
    let secret = std::fs::read_to_string(find(&cfg.signing_key_file)).context("нет signing.key")?;
    let b = bucket(&cfg)?;
    let mut m = current_manifest(&b, "alpha").await?.ok_or(anyhow!("на сервере нет версии"))?;
    let text = text.trim();
    if text == "-" {
        // Удалить новость текущей версии.
        let before = m.news.len();
        let v = m.version.clone();
        m.news.retain(|n| n.version != v);
        if m.news.len() == before {
            bail!("у версии {v} нет новости");
        }
    } else {
        match m.news.first_mut() {
            Some(n) if n.version == m.version => n.text = text.to_string(),
            _ => m.news.insert(0, NewsItem { date: today(), version: m.version.clone(), text: text.to_string() }),
        }
    }
    let env = seal(&secret, &m)?;
    let r = b
        .put_object_with_content_type("channels/alpha/manifest", &serde_json::to_vec(&env)?, "application/json")
        .await?;
    if r.status_code() != 200 {
        bail!("не удалось записать манифест: {}", r.status_code());
    }
    if text == "-" {
        println!("Новость версии {} удалена.", m.version);
    } else {
        println!("Новость версии {} обновлена.", m.version);
    }
    Ok(())
}

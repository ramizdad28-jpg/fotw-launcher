//! Общая логика лаунчера и инструмента публикации:
//! манифест, подпись Ed25519, локальный индекс, план обновления и докачка.

use anyhow::{anyhow, bail, Context, Result};
pub use base64::{engine::general_purpose::STANDARD as B64, Engine as B64Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Папка служебных файлов лаунчера внутри папки игры.
pub const STATE_DIR: &str = ".fotw";
const PART_EXT: &str = "fotwpart";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NewsItem {
    pub date: String,
    pub version: String,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Manifest {
    pub version: String,
    pub channel: String,
    pub created: String,
    /// Путь к .exe игры относительно папки установки.
    pub exe: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub news: Vec<NewsItem>,
    pub files: Vec<FileEntry>,
}

impl Manifest {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// Проверяет, что все пути безопасны (относительные, без `..`), а хэши корректны.
    pub fn validate(&self) -> Result<()> {
        check_rel_path(&self.exe)?;
        if !self.exe.to_ascii_lowercase().ends_with(".exe") || is_user_data(&self.exe) || !self.files.iter().any(|f| f.path == self.exe) { bail!("Игра отсутствует в манифесте"); }
        let mut seen = std::collections::HashSet::new();
        for f in &self.files {
            check_rel_path(&f.path)?;
            if f.sha256.len() != 64 || !f.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("плохой хэш у {}", f.path);
            }
            if !seen.insert(f.path.to_lowercase()) {
                bail!("файл указан дважды: {}", f.path);
            }
        }
        Ok(())
    }
}

pub fn check_rel_path(p: &str) -> Result<()> {
    if p.split('/').any(|part| part.is_empty() || part.ends_with([' ', '.'])) || p.contains('\\') || p.contains(':') {
        bail!("недопустимый путь: {p}");
    }
    let path = Path::new(p);
    for c in path.components() {
        match c {
            Component::Normal(s) => {
                let s = s.to_string_lossy();
                if s.eq_ignore_ascii_case(STATE_DIR) || s.ends_with(PART_EXT) {
                    bail!("недопустимый путь: {p}");
                }
            }
            _ => bail!("недопустимый путь: {p}"),
        }
    }
    Ok(())
}

/// Личные данные игрока (сохранения, настройки, логи, отчёты): лаунчер их не качает,
/// не перезаписывает и не удаляет, а fotw-publish не выкладывает.
pub fn is_user_data(p: &str) -> bool {
    p.split('/').any(|c| c.eq_ignore_ascii_case("Saved"))
}

// ---------- подпись ----------

pub fn generate_key() -> (String, String) {
    let sk = SigningKey::generate(&mut rand_core::OsRng);
    (B64.encode(sk.to_bytes()), B64.encode(sk.verifying_key().to_bytes()))
}

pub fn sign(secret_b64: &str, data: &[u8]) -> Result<String> {
    let bytes: [u8; 32] = B64
        .decode(secret_b64.trim())?
        .try_into()
        .map_err(|_| anyhow!("ключ подписи повреждён"))?;
    Ok(B64.encode(SigningKey::from_bytes(&bytes).sign(data).to_bytes()))
}

pub fn verify(public_b64: &str, data: &[u8], sig_b64: &str) -> Result<()> {
    let pk: [u8; 32] = B64
        .decode(public_b64.trim())?
        .try_into()
        .map_err(|_| anyhow!("открытый ключ повреждён"))?;
    let sig: [u8; 64] = B64
        .decode(sig_b64.trim())?
        .try_into()
        .map_err(|_| anyhow!("подпись повреждена"))?;
    VerifyingKey::from_bytes(&pk)?
        .verify(data, &Signature::from_bytes(&sig))
        .map_err(|_| anyhow!("подпись манифеста не сходится: обновление не от автора игры"))
}

/// Разбирает манифест только после проверки подписи.
pub fn parse_signed(public_b64: &str, bytes: &[u8], sig_b64: &str) -> Result<Manifest> {
    verify(public_b64, bytes, sig_b64)?;
    let m: Manifest = serde_json::from_slice(bytes).context("манифест не читается")?;
    m.validate()?;
    Ok(m)
}

// ---------- хэши ----------

pub async fn hash_file(path: &Path, on_bytes: &mut (dyn FnMut(u64) + Send)) -> Result<String> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        on_bytes(n as u64);
    }
    Ok(hex::encode(h.finalize()))
}

// ---------- локальный индекс ----------

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Installed {
    pub version: Option<String>,
    pub exe: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub files: BTreeMap<String, FileEntry>,
}

impl Installed {
    fn path(root: &Path) -> PathBuf {
        root.join(STATE_DIR).join("installed.json")
    }
    pub fn load(root: &Path) -> Installed {
        std::fs::read(Self::path(root))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        let p = Self::path(root);
        std::fs::create_dir_all(p.parent().unwrap())?;
        let tmp = p.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, &p)?;
        Ok(())
    }
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Plan {
    pub download: Vec<FileEntry>,
    pub download_bytes: u64,
    /// Файлы прошлой версии, которых нет в новой: их удалим.
    pub remove: Vec<String>,
}

/// Быстрый план: верим индексу, проверяем только наличие и размер файлов.
/// `deep = true` пересчитывает хэши всех файлов на диске (кнопка «Проверить файлы»).
pub async fn make_plan(
    root: &Path,
    m: &Manifest,
    deep: bool,
    on_bytes: &mut (dyn FnMut(u64) + Send),
) -> Result<Plan> {
    let inst = Installed::load(root);
    let mut plan = Plan::default();
    for f in m.files.iter().filter(|f| !is_user_data(&f.path)) {
        let p = root.join(&f.path);
        let meta = tokio::fs::metadata(&p).await.ok();
        let ok = match meta {
            Some(md) if md.len() == f.size => {
                if deep || [".exe", ".dll"].iter().any(|ext| f.path.to_ascii_lowercase().ends_with(ext)) {
                    hash_file(&p, on_bytes).await.ok().as_deref() == Some(f.sha256.as_str())
                } else {
                    inst.files.get(&f.path).map(|e| e.sha256 == f.sha256).unwrap_or(false)
                }
            }
            _ => false,
        };
        if !ok {
            plan.download_bytes += f.size;
            plan.download.push(f.clone());
        }
    }
    let new: std::collections::HashSet<_> = m.files.iter().map(|f| f.path.as_str()).collect();
    plan.remove = inst
        .files
        .keys()
        .filter(|k| !new.contains(k.as_str()) && check_rel_path(k).is_ok() && !is_user_data(k))
        .cloned()
        .collect();
    Ok(plan)
}

// ---------- скачивание ----------

#[derive(Serialize, Clone, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub speed: f64,
    pub file: String,
    pub index: usize,
    pub count: usize,
    /// Пусто, если связь в порядке; иначе текст ошибки и идёт повтор.
    pub retry: String,
}

pub struct Client {
    pub direct: bool,
    small: AtomicBool,
    pub http: reqwest::Client,
    pub base: String,
    pub key: String,
    /// Лимит скорости в байтах в секунду, 0 — без лимита. Можно менять во время скачивания.
    pub limit: Arc<std::sync::atomic::AtomicU64>,
}

impl Client {
    pub fn new(base: &str, key: &str) -> Result<Client> {
        Ok(Client {
            direct: false,
            small: AtomicBool::new(false),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(60))
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("fotw-launcher/", env!("CARGO_PKG_VERSION")))
                .build()?,
            base: base.trim_end_matches('/').to_string(),
            key: key.trim().to_string(),
            limit: Default::default(),
        })
    }

    async fn get(&self, url: &str) -> Result<reqwest::Response> {
        let r = self.http.get(url).bearer_auth(&self.key).send().await?;
        match r.status().as_u16() {
            200 | 206 => Ok(r),
            401 | 403 => bail!("KEY: ключ доступа не принят. Проверь ключ или попроси новый."),
            404 => bail!("на сервере нет файла: {url}"),
            s => bail!("сервер ответил {s}"),
        }
    }

    /// Манифест и подпись лежат в одном файле, поэтому замена версии атомарна.
    pub async fn manifest(&self, channel: &str, public_key: &str) -> Result<Manifest> {
        Ok(self.signed_manifest(channel, public_key).await?.0)
    }

    /// Retain the original signed bytes for offline verification. Do not reserialize
    /// the manifest to reconstruct its signature.
    pub async fn signed_manifest(
        &self,
        channel: &str,
        public_key: &str,
    ) -> Result<(Manifest, Envelope)> {
        let url = format!("{}/v1/{}/manifest", self.base, channel);
        let env: Envelope = self.get(&url).await?.json().await.context("ответ сервера не читается")?;
        let m = open_envelope(public_key, &env)?;
        if m.channel != channel { bail!("Не совпадает канал игры"); }
        Ok((m, env))
    }
}

/// Подписанный манифест: `m` — байты манифеста в base64, `sig` — подпись Ed25519 этих байт.
#[derive(Serialize, Deserialize, Clone)]
pub struct Envelope {
    pub m: String,
    pub sig: String,
}

pub fn seal(secret_b64: &str, m: &Manifest) -> Result<Envelope> {
    m.validate()?;
    let bytes = serde_json::to_vec(m)?;
    Ok(Envelope { sig: sign(secret_b64, &bytes)?, m: B64.encode(bytes) })
}

pub const ALPHA_NEXT: &str = include_str!("../../launcher/src-tauri/signing-next.pub");
const ALPHA_RETIRED: &str = include_str!("../../launcher/src-tauri/signing.pub");
const LEGACY_ALPHA_SHA256: &str = "aeebc8418a90146abc16d6f725cdee2dc56110b7f47180d623de5e36c11d9bb6";

pub fn open_envelope(public_b64: &str, e: &Envelope) -> Result<Manifest> {
    let bytes = B64.decode(&e.m)?;
    // Only the pre-rotation manifest remains valid under the retired alpha key.
    if public_b64.trim() == ALPHA_NEXT.trim() &&
        hex::encode(Sha256::digest(&bytes)) == LEGACY_ALPHA_SHA256 {
        return parse_signed(ALPHA_RETIRED, &bytes, &e.sig);
    }
    parse_signed(public_b64, &bytes, &e.sig)
}

/// Скачивает файлы по плану в папку `root` с докачкой и проверкой хэша.
/// Ошибки сети не останавливают работу: идёт повтор с паузой, пока не нажата «Пауза».
pub async fn download(
    c: &Client,
    root: &Path,
    m: &Manifest,
    plan: &Plan,
    stop: Arc<AtomicBool>,
    report: impl FnMut(&Progress) + Send,
) -> Result<bool> {
    download_with_retry_limit(c, root, m, plan, stop, None, report).await
}

/// As download(), but a client staging a separate build can limit retries per
/// object. None retains the original unlimited retry policy for existing callers.
pub async fn download_with_retry_limit(
    c: &Client,
    root: &Path,
    m: &Manifest,
    plan: &Plan,
    stop: Arc<AtomicBool>,
    retry_limit: Option<u32>,
    mut report: impl FnMut(&Progress) + Send,
) -> Result<bool> {
    let mut pr = Progress {
        total: plan.download_bytes,
        count: plan.download.len(),
        ..Default::default()
    };
    let mut speed = Speed::new();
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    for (i, f) in plan.download.iter().enumerate() {
        pr.index = i + 1;
        pr.file = f.path.clone();
        let dest = root.join(&f.path);
        let part = PathBuf::from(format!("{}.{PART_EXT}", dest.display()));
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let file_start = pr.done;
        let mut backoff = 2u64;
        let mut attempts_left = retry_limit;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            match fetch_one(c, f, &part, &stop, &mut |have| {
                pr.done = file_start + have;
                speed.push(pr.done);
                if last_emit.elapsed() >= Duration::from_millis(250) {
                    pr.speed = speed.rate();
                    pr.retry.clear();
                    report(&pr);
                    last_emit = Instant::now();
                }
            })
            .await
            {
                Ok(true) => break,
                Ok(false) => return Ok(false),
                Err(e) => {
                    let msg = e.to_string();
                    if msg.starts_with("KEY:") || msg.contains("на сервере нет") {
                        return Err(e);
                    }
                    if let Some(left) = attempts_left.as_mut() {
                        if *left == 0 || e.is::<std::io::Error>() || e.is::<InvalidObject>() {
                            return Err(e);
                        }
                        *left -= 1;
                    }
                    pr.retry = msg;
                    pr.speed = 0.0;
                    report(&pr);
                    for _ in 0..backoff {
                        if stop.load(Ordering::Relaxed) {
                            return Ok(false);
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    backoff = (backoff * 2).min(30);
                }
            }
        }
        // Preserve the installed file if Windows refuses replacement.
        tokio::fs::rename(&part, &dest).await.with_context(|| {
            format!("не удалось заменить {} (игра запущена?)", f.path)
        })?;
        let mut inst = Installed::load(root);
        inst.files.insert(f.path.clone(), f.clone());
        inst.save(root)?;
        pr.done = file_start + f.size;
    }

    // Всё скачано: убираем файлы прошлой версии и записываем новую версию.
    for p in &plan.remove {
        let _ = tokio::fs::remove_file(root.join(p)).await;
    }
    let mut inst = Installed::load(root);
    inst.files.retain(|k, _| !is_user_data(k) && m.files.iter().any(|f| &f.path == k));
    for f in m.files.iter().filter(|f| !is_user_data(&f.path)) {
        inst.files.insert(f.path.clone(), f.clone());
    }
    inst.version = Some(m.version.clone());
    inst.exe = Some(m.exe.clone());
    inst.args = m.args.clone();
    inst.save(root)?;
    pr.speed = 0.0;
    pr.retry.clear();
    report(&pr);
    Ok(true)
}

const SMALL: u64 = 12 * 1024;

async fn block(http: &reqwest::Client, url: &str, start: u64, step: u64, size: u64) -> Result<Vec<u8>> {
    let end = (start + step).min(size) - 1;
    let req = http.get(url).timeout(Duration::from_secs(12))
        .header("Range", format!("bytes={start}-{end}"));
    let mut r = req.send().await.map_err(|e| e.without_url())?;
    if r.status().as_u16() != 206 {
        bail!("R2 HTTP {}", r.status());
    }
    let expected = format!("bytes {start}-{end}/{size}");
    if r.headers().get("content-range").and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
        bail!("R2 вернул другой диапазон");
    }
    let len = (end - start + 1) as usize;
    let mut data = Vec::with_capacity(len);
    if r.content_length() != Some(len as u64) { bail!("R2: неверная длина ответа"); }
    while let Some(bytes) = r.chunk().await.map_err(|e| e.without_url())? {
        if data.len() + bytes.len() > len {
            bail!("R2 превысил размер блока");
        }
        data.extend_from_slice(&bytes);
        if data.len() == len { break; }
    }
    if data.len() != len {
        bail!("Связь с R2 прервалась");
    }
    Ok(data)
}

async fn ranges(c: &Client, url: &str, size: u64, part: &Path, mut have: u64,
    stop: &AtomicBool, on: &mut (dyn FnMut(u64) + Send)) -> Result<bool> {
    let mut out = tokio::fs::OpenOptions::new().create(true).append(true).open(part).await?;
    let initial = have;
    let began = Instant::now();
    on(have);
    let isolated = reqwest::Client::builder().pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none()).http1_only().build()?;
    while have < size {
        let step = if c.small.load(Ordering::Relaxed) { SMALL } else { 512 * 1024 };
        let mut blocks = futures_util::stream::iter((have..size).step_by(step as usize))
            .map(|pos| block(if step == SMALL { &isolated } else { &c.http }, url, pos, step, size))
            .buffered(if step == SMALL { 6 } else { 2 });
        while let Some(result) = blocks.next().await {
            if stop.load(Ordering::Relaxed) {
                out.flush().await?;
                return Ok(false);
            }
            #[cfg(test)] if result.is_err() { eprintln!("failed at {have} step {step}"); }
            let bytes = match result {
                Ok(data) => data,
                Err(err) => {
                    out.flush().await?;
                    if step == SMALL || size - have <= SMALL || err.to_string().starts_with("R2 HTTP") {
                        return Err(err);
                    }
                    c.small.store(true, Ordering::Relaxed);
                    break;
                }
            };
            out.write_all(&bytes).await?;
            have += bytes.len() as u64;
            on(have);
            let lim = c.limit.load(Ordering::Relaxed);
            if lim > 0 {
                let target = Duration::from_secs_f64((have - initial) as f64 / lim as f64);
                tokio::time::sleep(target.saturating_sub(began.elapsed())).await;
            }
        }
    }
    out.flush().await?;
    Ok(true)
}

/// A retried network request cannot establish trust in incorrect bytes.
#[derive(Debug)]
pub struct InvalidObject(String);

impl std::fmt::Display for InvalidObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidObject {}

/// Качает один файл в `.fotwpart`, продолжая с места обрыва. Ok(false) — пауза.
async fn fetch_one(
    c: &Client,
    f: &FileEntry,
    part: &Path,
    stop: &AtomicBool,
    on: &mut (dyn FnMut(u64) + Send),
) -> Result<bool> {
    let mut have = tokio::fs::metadata(part).await.map(|m| m.len()).unwrap_or(0);
    if have > f.size {
        tokio::fs::remove_file(part).await?;
        have = 0;
    }
    if f.size == 0 && !part.try_exists()? {
        tokio::fs::OpenOptions::new().create_new(true).write(true).open(part).await?;
    }
    if have < f.size && c.direct {
        #[derive(Deserialize)]
        struct Link { url: String }
        let link: Link = c.get(&format!("{}/v1/direct/{}", c.base, f.sha256)).await?
            .json().await.map_err(|_| anyhow!("Не удалось получить ссылку R2"))?;
        let url = reqwest::Url::parse(&link.url)?;
        if url.scheme() != "https" || url.host_str() != Some("e43feaa6a01a7ede4525ed246c108e91.r2.cloudflarestorage.com")
            || url.port().is_some() || !url.username().is_empty() || url.password().is_some()
            || url.path() != format!("/fotw-builds/objects/{}", f.sha256) {
            bail!("Неверная ссылка на файл игры");
        }
        if !ranges(c, &link.url, f.size, part, have, stop, on).await? {
            return Ok(false);
        }
    } else if have < f.size {
        let url = format!("{}/v1/objects/{}", c.base, f.sha256);
        let mut req = c.http.get(&url).bearer_auth(&c.key);
        if have > 0 {
            req = req.header("Range", format!("bytes={have}-"));
        }
        let r = req.send().await?;
        let status = r.status().as_u16();
        match status {
            206 => {}
            200 => have = 0, // сервер прислал файл целиком
            401 | 403 => bail!("KEY: ключ доступа не принят. Проверь ключ или попроси новый."),
            404 => bail!("на сервере нет файла {}", f.path),
            416 => {
                tokio::fs::remove_file(part).await.ok();
                bail!("файл на сервере изменился, начинаю заново");
            }
            s => bail!("сервер ответил {s}"),
        }
        let mut out = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(have > 0)
            .truncate(have == 0)
            .open(part)
            .await?;
        on(have);
        let started = Instant::now();
        let mut got_now = 0u64;
        let mut body = r.bytes_stream();
        while let Some(chunk) = body.next().await {
            if stop.load(Ordering::Relaxed) {
                out.flush().await?;
                return Ok(false);
            }
            let chunk = chunk?;
            out.write_all(&chunk).await?;
            have += chunk.len() as u64;
            got_now += chunk.len() as u64;
            let lim = c.limit.load(Ordering::Relaxed);
            if lim > 0 {
                let should = Duration::from_secs_f64(got_now as f64 / lim as f64);
                let el = started.elapsed();
                if should > el {
                    tokio::time::sleep(should - el).await;
                }
            }
            if have > f.size {
                drop(out);
                tokio::fs::remove_file(part).await.ok();
                return Err(InvalidObject(format!("размер {} не совпал, качаю заново", f.path)).into());
            }
            on(have);
        }
        out.flush().await?;
        if have < f.size {
            bail!("связь прервалась");
        }
    }
    let got = hash_file(part, &mut |_| {}).await?;
    if got != f.sha256 {
        tokio::fs::remove_file(part).await.ok();
        return Err(InvalidObject(format!("файл {} пришёл повреждённым, качаю заново", f.path)).into());
    }
    Ok(true)
}

struct Speed {
    pts: std::collections::VecDeque<(Instant, u64)>,
}
impl Speed {
    fn new() -> Self {
        Speed { pts: Default::default() }
    }
    fn push(&mut self, done: u64) {
        let now = Instant::now();
        self.pts.push_back((now, done));
        while self.pts.len() > 2 && now.duration_since(self.pts[0].0) > Duration::from_secs(5) {
            self.pts.pop_front();
        }
    }
    fn rate(&self) -> f64 {
        match (self.pts.front(), self.pts.back()) {
            (Some(a), Some(b)) if b.0 > a.0 => {
                (b.1.saturating_sub(a.1)) as f64 / b.0.duration_since(a.0).as_secs_f64()
            }
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resume_after_truncated_response() {
        use std::io::{BufRead, BufReader, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/object", server.local_addr().unwrap());
        let bytes: Vec<u8> = (0..40001).map(|i| (i % 251) as u8).collect();
        let expected = bytes.clone();
        let task = std::thread::spawn(move || {
            for _ in 0..5 {
                let (mut socket, _) = server.accept().unwrap();
                let mut start = 0;
                let mut end = 0;
                for line in BufReader::new(&socket).lines() {
                    let line = line.unwrap().to_lowercase();
                    if line.is_empty() { break; }
                    if let Some(range) = line.strip_prefix("range: bytes=") {
                        let (a,b) = range.split_once('-').unwrap();
                        start = a.parse::<usize>().unwrap();
                        end = b.parse::<usize>().unwrap();
                    }
                }
                assert!(start >= 123);
                let len = end + 1 - start;
                write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/40001\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n").unwrap();
                socket.write_all(&bytes[start..start+len.min(16384)]).unwrap();
            }
        });
        let path = std::env::temp_dir().join(format!("fotw-resume-{}.tmp",std::process::id()));
        std::fs::write(&path, &expected[..123]).unwrap();
        let c = Client::new("", "").unwrap();
        let stop = AtomicBool::new(false);
        assert!(ranges(&c,&url,40001,&path,123,&stop,&mut |_|{}).await.unwrap());
        task.join().unwrap();
        assert!(c.small.load(Ordering::Relaxed));
        assert!(std::fs::read(&path).unwrap() == expected);
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    #[ignore = "manual live check with a player key on stdin"]
    async fn live_direct() -> Result<()> {
        let mut token = String::new();
        std::io::stdin().read_line(&mut token)?;
        let mut c = Client::new("https://fotw-files.fotw-5845a5.workers.dev", &token)?;
        c.direct = true;
        let m = c.manifest("alpha", ALPHA_NEXT).await?;
        let f = &m.files[0];
        let path = std::env::temp_dir().join(format!("fotw-live-{}.tmp",std::process::id()));
        std::fs::File::create_new(&path)?;
        let stop = AtomicBool::new(false);
        let first = fetch_one(&c, f, &path, &stop, &mut |_| {}).await;
        std::fs::remove_file(&path)?;
        assert!(first.context("large")?);
        c.small.store(true, Ordering::Relaxed);
        std::fs::File::create_new(&path)?;
        let second = fetch_one(&c, f, &path, &stop, &mut |_| {}).await;
        std::fs::remove_file(&path)?;
        assert!(second.context("small")?);
        Ok(())
    }

    #[test]
    fn paths() {
        assert!(check_rel_path("Game/Content/Paks/a.pak").is_ok());
        for bad in ["../x", "/etc", "C:/x", "a\\b", ".fotw/installed.json", "a/b.fotwpart", ""] {
            assert!(check_rel_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn user_data() {
        assert!(is_user_data("FallenOfTheWild/Saved/SaveGames/a.sav"));
        assert!(is_user_data("Engine/Saved/Config/x.ini"));
        assert!(!is_user_data("FallenOfTheWild/Content/Paks/a.pak"));
    }

    #[test]
    fn versions() {
        assert!(newer("0.2.0", "0.1.9"));
        assert!(newer("0.10.0", "0.9.1"));
        assert!(!newer("0.2.0", "0.2.0"));
    }

    #[test]
    fn legacy_manifest_when_provided() {
        let Ok(file) = std::env::var("FOTW_MANIFEST_FIXTURE") else { return };
        let mut env: Envelope = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let m = open_envelope(ALPHA_NEXT, &env).unwrap();
        assert_eq!(m.version, "0.0.6");
        assert_eq!(m.files.len(), 61);
        env.m.push_str("AAAA");
        assert!(open_envelope(ALPHA_NEXT, &env).is_err());
    }

    #[test]
    fn sign_roundtrip() {
        let (sk, pk) = generate_key();
        let s = sign(&sk, b"hello").unwrap();
        assert!(verify(&pk, b"hello", &s).is_ok());
        assert!(verify(&pk, b"hellO", &s).is_err());
    }
}

/// Удаляет файлы игры из индекса и служебную папку. Сохранения и чужие файлы не трогает.
pub fn uninstall(root: &Path) -> Result<u64> {
    let inst = Installed::load(root);
    let mut freed = 0;
    for (p, e) in &inst.files {
        if check_rel_path(p).is_ok() && !is_user_data(p) && std::fs::remove_file(root.join(p)).is_ok() {
            freed += e.size;
        }
    }
    // Пустые папки, оставшиеся после игры.
    let mut dirs: Vec<PathBuf> = inst
        .files
        .keys()
        .filter(|p| !is_user_data(p))
        .filter_map(|p| Path::new(p).parent().map(|d| root.join(d)))
        .collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let mut d = d;
        while d.starts_with(root) && d != root && std::fs::remove_dir(&d).is_ok() {
            d.pop();
        }
    }
    let _ = std::fs::remove_dir_all(root.join(STATE_DIR));
    Ok(freed)
}

/// Сравнение версий вида 1.2.3: true, если `a` новее `b`.
pub fn newer(a: &str, b: &str) -> bool {
    let p = |s: &str| s.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    p(a) > p(b)
}

/// Описание свежей версии лаунчера (latest.json в релизе GitHub).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LauncherRelease {
    pub version: String,
    pub url: String,
    pub sha256: String,
    /// Подпись Ed25519 байтов установщика, base64.
    pub sig: String,
    #[serde(default)]
    pub metadata_sig: String,
    #[serde(default)]
    pub notes: String,
}

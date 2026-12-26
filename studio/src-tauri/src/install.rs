//! Validate an existing installation without migrating or editing it.
//! Only a catalog-verified manifest or the reviewed FOTW index may authorize code.
//! The caller verifies the signature, game/channel and package identity before
//! passing a manifest. Never deserialize a Manifest from WebView arguments here.

use anyhow::{anyhow, bail, ensure, Result};
use fotw_core::{
    check_rel_path, hash_file, is_user_data, Installed, Manifest, Progress, STATE_DIR,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

// Canonical index of the verified alpha 0.0.7 manifest. Pin the complete file
// set, version, executable and arguments, not just the bootstrap executable.
// JSON UTF-8 of [version,exe,args,[[path,size,sha256],...]] sorted by path.
const FOTW_INDEX_SHA256: &str = "221ffec05931fea442f2ae3ba491bfab7f8bb40f7ca822e0a3606ac4850fdeec";
const MAX_INDEX: u64 = 16 * 1024 * 1024;
const BAD_FOLDER: &str = "Папка игры недоступна. Проверьте путь и подключение диска.";
const INDIRECT: &str = "В пути есть ссылка или точка подключения. Выберите папку игры напрямую.";
const BAD_INDEX: &str =
    "Индекс .fotw/installed.json повреждён. Выберите другую папку или восстановите установку.";
const BAD_EXE: &str = "Не найден EXE игры. Выберите корневую папку с исполняемым файлом.";
const DENIED: &str = "Не удаётся прочитать файлы игры. Проверьте права доступа и закройте другие программы установки.";
const UNVERIFIED: &str = "Версия или файлы установки не подтверждены. Проверьте обновления с ключом доступа или выберите другую папку.";
const EXTRA_CODE: &str = "В папке обнаружен посторонний исполняемый файл или библиотека. Выберите чистую установку игры.";

fn fingerprint(index: &Installed) -> Result<String> {
    let files: Vec<_> = index
        .files
        .values()
        .map(|f| (&f.path, f.size, &f.sha256))
        .collect();
    let bytes = serde_json::to_vec(&(&index.version, &index.exe, &index.args, files))
        .map_err(|_| anyhow!(BAD_INDEX))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

// Checked on every use, including a cache reloaded from RAMVERIC Launcher settings.
// A hash of the values alone would not bind the map's lookup keys.
pub(crate) fn require_pin(index: &Installed) -> Result<()> {
    ensure!(
        index.files.iter().all(|(p, f)| p == &f.path) && fingerprint(index)? == FOTW_INDEX_SHA256,
        UNVERIFIED
    );
    Ok(())
}

fn indirect(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

// Also check ancestors: a regular file can be reached through a junction.
fn local_root(root: &Path) -> Result<PathBuf> {
    ensure!(
        root.is_absolute()
            && root.parent().is_some()
            && !root.components().any(|c| matches!(c, Component::ParentDir)),
        "Укажите полный путь к папке игры на локальном диске."
    );
    #[cfg(windows)]
    {
        use std::path::Prefix;
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        let drive = match root.components().next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
                _ => bail!("Выберите папку на локальном диске."),
            },
            _ => bail!("Выберите папку на локальном диске."),
        };
        let volume = [drive as u16, b':' as u16, b'\\' as u16, 0];
        // SAFETY: null-terminated drive root, live until the call returns.
        // Accept removable, fixed, optical and RAM disks, excluding mapped drives.
        let kind = unsafe { GetDriveTypeW(volume.as_ptr()) };
        ensure!(
            matches!(kind, 2 | 3 | 5 | 6),
            "Выберите папку на локальном диске."
        );
    }
    let parents: Vec<_> = root.ancestors().collect();
    for p in parents.into_iter().rev() {
        let md = fs::symlink_metadata(p).map_err(|_| anyhow!(BAD_FOLDER))?;
        ensure!(!indirect(&md), INDIRECT);
        ensure!(md.is_dir(), BAD_FOLDER);
    }
    root.canonicalize().map_err(|_| anyhow!(BAD_FOLDER))
}

// No write or delete sharing on game files. Keep handles through CreateProcess.
// Directory handles prevent renames but still permit normal writes by the game.
fn lock(path: &Path, directory: bool, missing: &'static str) -> Result<File> {
    let describe = |e: io::Error| {
        if e.kind() == io::ErrorKind::NotFound {
            anyhow!(missing)
        } else {
            anyhow!(DENIED)
        }
    };
    let md = fs::symlink_metadata(path).map_err(describe)?;
    ensure!(!indirect(&md), INDIRECT);
    ensure!(if directory { md.is_dir() } else { md.is_file() }, missing);
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        const SHARE_WRITE: u32 = 2;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        if directory {
            opts.share_mode(SHARE_READ | SHARE_WRITE)
                .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS);
        } else {
            opts.share_mode(SHARE_READ).custom_flags(OPEN_REPARSE_POINT);
        }
    }
    let file = opts.open(path).map_err(describe)?;
    let md = file.metadata().map_err(|_| anyhow!(DENIED))?;
    ensure!(!indirect(&md), INDIRECT);
    ensure!(if directory { md.is_dir() } else { md.is_file() }, missing);
    Ok(file)
}

fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(md) => {
            ensure!(!indirect(&md), INDIRECT);
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(anyhow!(DENIED)),
    }
}

// Metadata only. A damaged or unreadable local index must never be treated
// as missing. Check .fotw itself before addressing anything underneath it.
pub(crate) fn missing_index(root: &Path) -> Result<bool> {
    local_root(root)?;
    let _root = lock(root, true, BAD_FOLDER)?;
    let dir = root.join(STATE_DIR);
    if exists(&dir)? {
        let _dir = lock(&dir, true, BAD_INDEX)?;
        if exists(&dir.join("installed.json"))? {
            return Ok(false);
        }
    }
    let _exe = lock(
        &root.join("FallenOfTheWild.exe"),
        false,
        "Не найден FallenOfTheWild.exe. Выберите корневую папку Fallen of the Wild.",
    )?;
    Ok(true)
}

// Installed::load intentionally treats corrupt and missing state identically.
// Import must distinguish those cases, and must never fall back on parse error.
fn read_index(root: &Path) -> Result<Option<Installed>> {
    let dir = root.join(STATE_DIR);
    if !exists(&dir)? {
        return Ok(None);
    }
    let _dir = lock(&dir, true, BAD_INDEX)?;
    let path = dir.join("installed.json");
    if !exists(&path)? {
        return Ok(None);
    }
    let file = lock(&path, false, BAD_INDEX)?;
    let mut bytes = Vec::new();
    file.take(MAX_INDEX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!(BAD_INDEX))?;
    ensure!(bytes.len() as u64 <= MAX_INDEX, BAD_INDEX);
    let mut index: Installed = serde_json::from_slice(&bytes).map_err(|_| anyhow!(BAD_INDEX))?;
    ensure!(index.files.iter().all(|(p, f)| p == &f.path), BAD_INDEX);
    index.files.retain(|p, _| !is_user_data(p));
    Ok(Some(index))
}

fn from_manifest(m: &Manifest) -> Result<Installed> {
    m.validate().map_err(|_| anyhow!(UNVERIFIED))?;
    Ok(Installed {
        version: Some(m.version.clone()),
        exe: Some(m.exe.clone()),
        args: m.args.clone(),
        files: m
            .files
            .iter()
            .filter(|f| !is_user_data(&f.path))
            .map(|f| (f.path.clone(), f.clone()))
            .collect(),
    })
}

fn approved_index(root: &Path, game_id: &str, trusted: Option<&Manifest>) -> Result<Installed> {
    let local = read_index(root)?;
    if let Some(m) = trusted {
        let expected = from_manifest(m)?;
        if let Some(index) = local {
            ensure!(
                index.version == expected.version
                    && index.exe == expected.exe
                    && index.args == expected.args
                    && index.files == expected.files,
                UNVERIFIED
            );
        }
        // A manually selected copy may not have a launcher index. Use only
        // signed metadata in memory, leaving the original folder untouched.
        return Ok(expected);
    }
    ensure!(game_id == "fotw", UNVERIFIED);
    let Some(index) = local else {
        ensure!(
            exists(&root.join("FallenOfTheWild.exe"))?,
            "Не найден FallenOfTheWild.exe. Выберите корневую папку Fallen of the Wild."
        );
        bail!("Не найден индекс .fotw/installed.json. Выберите папку FOTW заново для проверки файлов.");
    };
    require_pin(&index)?;
    Ok(index)
}

fn check_relative(path: &str) -> Result<()> {
    check_rel_path(path).map_err(|_| anyhow!(UNVERIFIED))?;
    ensure!(!is_user_data(path), UNVERIFIED);
    for part in path.split('/') {
        ensure!(
            !part
                .chars()
                .any(|c| c.is_control() || "<>\"|?*".contains(c)),
            UNVERIFIED
        );
        let stem = part
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let numbered_device = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|s| {
                s.chars().count() == 1
                    && s.chars()
                        .all(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'))
            });
        ensure!(
            !numbered_device
                && !matches!(
                    stem.as_str(),
                    "AUX" | "NUL" | "CON" | "PRN" | "CONIN$" | "CONOUT$"
                ),
            UNVERIFIED
        );
    }
    Ok(())
}

fn runtime(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".exe",
        ".dll",
        ".asi",
        ".pyd",
        ".ocx",
        ".cpl",
        ".com",
        ".scr",
        ".sys",
        ".bat",
        ".cmd",
        ".ps1",
        ".exe.manifest",
        ".exe.local",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

// Detect unexpected code next to the game, including in otherwise unindexed
// plugin folders. Do not enter the personal Saved tree or the launcher's state.
fn reject_extra_code(root: &Path, index: &Installed) -> Result<()> {
    let mut allowed: HashSet<_> = index.files.keys().map(|p| p.to_lowercase()).collect();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let _dir = lock(&dir, true, BAD_FOLDER)?;
        for entry in fs::read_dir(&dir).map_err(|_| anyhow!(DENIED))? {
            let item = entry.map_err(|_| anyhow!(DENIED))?;
            let name = item.file_name().to_string_lossy().to_lowercase();
            if name == "saved" || (dir == root && name == STATE_DIR) {
                continue;
            }
            let path = item.path();
            let md = fs::symlink_metadata(&path).map_err(|_| anyhow!(DENIED))?;
            ensure!(!indirect(&md), INDIRECT);
            if md.is_dir() {
                ensure!(!name.ends_with(".exe.local"), EXTRA_CODE);
                pending.push(path);
            } else if runtime(&name) {
                let relative = path.strip_prefix(root).map_err(|_| anyhow!(INDIRECT))?;
                let key = relative.to_string_lossy().replace('\\', "/").to_lowercase();
                ensure!(allowed.remove(&key), EXTRA_CODE);
            }
        }
    }
    Ok(())
}

struct Checked {
    root: PathBuf,
    index: Installed,
    _leases: Vec<File>,
}

fn prepare(root: PathBuf, resolve: impl FnOnce(&Path) -> Result<Installed>) -> Result<Checked> {
    let base = local_root(&root)?;
    let mut leases = vec![lock(&root, true, BAD_FOLDER)?];
    let index = resolve(&root)?;
    let relative = index.exe.as_deref().ok_or_else(|| anyhow!(BAD_EXE))?;
    ensure!(
        relative.to_ascii_lowercase().ends_with(".exe") && index.files.contains_key(relative),
        BAD_EXE
    );
    let mut dirs = BTreeSet::new();
    // Check the main EXE first so a wrong folder always gets a useful error.
    let first = index.files.get(relative).ok_or_else(|| anyhow!(BAD_EXE))?;
    for entry in std::iter::once(first).chain(index.files.values().filter(|f| f.path != relative)) {
        check_relative(&entry.path)?;
        let is_exe = entry.path.to_ascii_lowercase().ends_with(".exe");
        let missing = if is_exe {
            BAD_EXE
        } else {
            "Не хватает файлов игры. Проверьте папку или восстановите установку."
        };
        let mut path = root.clone();
        let mut parts = entry.path.split('/').peekable();
        while let Some(part) = parts.next() {
            path.push(part);
            if parts.peek().is_some() && dirs.insert(path.clone()) {
                leases.push(lock(&path, true, missing)?);
            }
        }
        let file = lock(&path, false, missing)?;
        ensure!(
            path.canonicalize()
                .map_err(|_| anyhow!(DENIED))?
                .starts_with(&base),
            INDIRECT
        );
        ensure!(
            file.metadata().map_err(|_| anyhow!(DENIED))?.len() == entry.size,
            "Размер файла игры не совпал. Проверьте установку перед запуском."
        );
        leases.push(file);
    }
    Ok(Checked {
        root,
        index,
        _leases: leases,
    })
}

// Recovery may borrow the exact same preflight and file locks, but cannot
// acquire a launchable Checked object without first satisfying the full pin.
pub(crate) fn recovery_locks(root: PathBuf, template: Installed) -> Result<Vec<File>> {
    let checked = prepare(root, |path| {
        ensure!(missing_index(path)?, BAD_INDEX);
        Ok(template)
    })?;
    Ok(checked._leases)
}

enum Source {
    Standard(Option<Manifest>),
    Recovered(Installed),
}

impl From<Option<&Manifest>> for Source {
    fn from(m: Option<&Manifest>) -> Self {
        Self::Standard(m.cloned())
    }
}

// Shared by indexed verification and offline recovery. The WebView receives
// only byte counts and a fixed label. Never expose a player's paths or names.
#[derive(Debug)]
pub(crate) struct Verification {
    event: Progress,
    last: Instant,
}

impl Verification {
    pub(crate) fn start(
        index: &Installed,
        deep: bool,
        report: &mut (impl FnMut(&Progress) + Send),
    ) -> Result<Self> {
        let total = index
            .files
            .values()
            .filter(|f| deep || runtime(&f.path))
            .try_fold(0u64, |sum, f| sum.checked_add(f.size))
            .ok_or_else(|| anyhow!(UNVERIFIED))?;
        let event = Progress {
            total,
            file: "Проверка файлов".to_owned(),
            ..Progress::default()
        };
        report(&event);
        Ok(Self {
            event,
            last: Instant::now(),
        })
    }

    fn advance(&mut self, n: u64, report: &mut (impl FnMut(&Progress) + Send)) {
        self.event.done = self.event.done.saturating_add(n);
        // Reserve the last event for success after all trust checks.
        if self.event.done < self.event.total && self.last.elapsed() >= Duration::from_millis(150) {
            report(&self.event);
            self.last = Instant::now();
        }
    }

    pub(crate) async fn digest(
        &mut self,
        path: &Path,
        report: &mut (impl FnMut(&Progress) + Send),
    ) -> Result<String> {
        hash_file(path, &mut |n| self.advance(n, report))
            .await
            .map_err(|_| anyhow!(DENIED))
    }

    pub(crate) fn finish(self, report: &mut (impl FnMut(&Progress) + Send)) -> Result<()> {
        ensure!(self.event.done == self.event.total, UNVERIFIED);
        report(&self.event);
        Ok(())
    }
}

async fn inspect(
    root: &Path,
    game_id: &str,
    source: impl Into<Source>,
    deep: bool,
    report: &mut (impl FnMut(&Progress) + Send),
) -> Result<Checked> {
    // All filesystem walks run off the UI thread, including on slow disks.
    let (path, id, source) = (root.to_owned(), game_id.to_owned(), source.into());
    let checked = tokio::task::spawn_blocking(move || {
        prepare(path, |root| match source {
            Source::Standard(m) => approved_index(root, &id, m.as_ref()),
            Source::Recovered(index) => {
                ensure!(id == "fotw", UNVERIFIED);
                require_pin(&index)?;
                if let Some(local) = read_index(root)? {
                    require_pin(&local)?;
                }
                Ok(index)
            }
        })
    })
    .await
    .map_err(|_| anyhow!(DENIED))??;
    let mut verification = Verification::start(&checked.index, deep, report)?;
    for entry in checked.index.files.values() {
        if deep || runtime(&entry.path) {
            let hash = verification
                .digest(&checked.root.join(&entry.path), report)
                .await?;
            ensure!(
                hash == entry.sha256,
                "Контрольная сумма файла игры не совпала. Запуск отменён. Восстановите установку или выберите другую папку."
            );
        }
    }
    let checked = tokio::task::spawn_blocking(move || -> Result<Checked> {
        reject_extra_code(&checked.root, &checked.index)?;
        Ok(checked)
    })
    .await
    .map_err(|_| anyhow!(DENIED))??;
    verification.finish(report)?;
    Ok(checked)
}

/// Validate paths, all sizes and the actual bytes of executable code.
/// With deep=true, also recompute every content checksum.
pub async fn verify(
    root: &Path,
    game_id: &str,
    trusted: Option<&Manifest>,
    deep: bool,
) -> Result<Installed> {
    verify_progress(root, game_id, trusted, deep, &mut |_| {}).await
}

pub async fn verify_progress(
    root: &Path,
    game_id: &str,
    trusted: Option<&Manifest>,
    deep: bool,
    report: &mut (impl FnMut(&Progress) + Send),
) -> Result<Installed> {
    Ok(inspect(root, game_id, trusted, deep, report).await?.index)
}

pub async fn verify_recovered(
    root: &Path,
    game_id: &str,
    recovered: &Installed,
    deep: bool,
) -> Result<Installed> {
    verify_recovered_progress(root, game_id, recovered, deep, &mut |_| {}).await
}

pub async fn verify_recovered_progress(
    root: &Path,
    game_id: &str,
    recovered: &Installed,
    deep: bool,
    report: &mut (impl FnMut(&Progress) + Send),
) -> Result<Installed> {
    let source = Source::Recovered(recovered.clone());
    Ok(inspect(root, game_id, source, deep, report).await?.index)
}

pub async fn launch_recovered(root: &Path, game_id: &str, recovered: &Installed) -> Result<Child> {
    launch_recovered_progress(root, game_id, recovered, &mut |_| {}).await
}

pub async fn launch_recovered_progress(
    root: &Path,
    game_id: &str,
    recovered: &Installed,
    report: &mut (impl FnMut(&Progress) + Send),
) -> Result<Child> {
    let source = Source::Recovered(recovered.clone());
    spawn(inspect(root, game_id, source, true, report).await?)
}

/// Always verify the entire package before spawning, including data archives.
/// No network, shell, caller arguments, game writes or save redirection.
pub async fn launch(root: &Path, game_id: &str, trusted: Option<&Manifest>) -> Result<Child> {
    launch_progress(root, game_id, trusted, &mut |_| {}).await
}

pub async fn launch_progress(
    root: &Path,
    game_id: &str,
    trusted: Option<&Manifest>,
    report: &mut (impl FnMut(&Progress) + Send),
) -> Result<Child> {
    spawn(inspect(root, game_id, trusted, true, report).await?)
}

fn spawn(checked: Checked) -> Result<Child> {
    let relative = checked
        .index
        .exe
        .as_deref()
        .ok_or_else(|| anyhow!(BAD_EXE))?;
    let exe = checked.root.join(relative);
    let result = Command::new(&exe)
        .args(&checked.index.args)
        .current_dir(exe.parent().unwrap_or(&checked.root))
        .spawn()
        .map_err(|err| match err.raw_os_error() {
            Some(193 | 216) => {
                anyhow!("Windows не распознаёт EXE игры. Проверьте файлы и версию Windows.")
            }
            Some(5 | 740) => anyhow!("Windows не разрешила запуск игры. Проверьте права доступа."),
            _ => {
                anyhow!("Не удалось запустить игру. Проверьте файлы и закройте другие экземпляры.")
            }
        });
    drop(checked);
    result
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;

//! Side-by-side installs for RAMVERIC Preview. The working game is only a
//! possible source of unchanged, hashed objects. The caller owns activation.
use anyhow::{anyhow, bail, ensure, Result};
use fotw_core::{
    download_with_retry_limit, is_user_data, make_plan, Client, FileEntry, Installed,
    InvalidObject, Manifest, Plan, Progress, STATE_DIR,
};
use fs2::FileExt;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const UNSAFE_DIR: &str =
    "Папка содержит ссылки, чужие файлы или другую установку. Выберите отдельную папку библиотеки.";
const BAD_PACKAGE: &str = "Состав пакета не прошёл проверку. Снова запросите обновления.";
const BAD_HASH: &str =
    "Файл повреждён или изменился. Повторите загрузку для проверки и замены повреждённого файла.";
const NO_SPACE: &str =
    "Недостаточно места для отдельной копии. Освободите место или выберите другой диск, затем продолжите загрузку.";
const NETWORK: &str =
    "Сервер загрузки недоступен. Проверьте соединение и продолжите загрузку. Уже полученные данные сохранены.";
const STORAGE: &str =
    "Не удалось записать файлы. Проверьте права на папку и доступность диска, затем повторите загрузку.";

fn disk_error(e: &io::Error) -> anyhow::Error {
    #[cfg(windows)]
    let full = matches!(e.raw_os_error(), Some(39 | 112 | 1295 | 1816));
    #[cfg(not(windows))]
    let full = matches!(e.raw_os_error(), Some(28 | 122));
    if full || e.kind() == io::ErrorKind::StorageFull {
        anyhow!(NO_SPACE)
    } else {
        anyhow!(STORAGE)
    }
}

// Neither the transport error (which can include a URL) nor an OS path goes
// directly into the webview or log.
fn transfer_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<InvalidObject>() {
        return anyhow!(BAD_HASH);
    }
    if let Some(io) = error.downcast_ref::<io::Error>() {
        return disk_error(io);
    }
    let message = error.to_string();
    if message.starts_with("KEY:") {
        anyhow!("Сервер отклонил ключ. Проверьте ключ доступа и повторите загрузку.")
    } else if message.contains("на сервере нет") {
        anyhow!("Файл недоступен на сервере. Снова запросите обновления или попробуйте позже.")
    } else if message.contains("R2") || message.contains("ссылка") {
        anyhow!("Прямая загрузка недоступна. Выключите R2 в настройках и повторите попытку.")
    } else {
        anyhow!(NETWORK)
    }
}

fn linked(m: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and mount points, not only symbolic links.
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}

fn single_link(path: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };

        let file = File::open(path)?;
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // The handle is live and GetFileInformationByHandle initializes the
        // caller-owned output on success.
        unsafe {
            if GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(info.assume_init().nNumberOfLinks == 1)
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(path.symlink_metadata()?.nlink() == 1)
    }
}

fn ensure_dir(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) => ensure!(m.is_dir() && !linked(&m), UNSAFE_DIR),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(path)?,
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn game_root(library: &Path, id: &str, active: Option<&Path>) -> Result<PathBuf> {
    ensure!(
        !id.is_empty()
            && id.len() <= 32
            && id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            && valid_name(id),
        BAD_PACKAGE
    );
    ensure!(
        library.is_absolute() && library.to_str().is_some(),
        UNSAFE_DIR
    );
    #[cfg(windows)]
    {
        use std::path::Prefix;
        ensure!(
            matches!(library.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
            UNSAFE_DIR
        );
    }

    // Visit each ancestor before creating descendants. In particular, never
    // create a scratch directory inside a selected FOTW installation or Saved.
    let mut root = PathBuf::new();
    for component in library.join("RAMVERIC Preview").join(id).components() {
        root.push(component.as_os_str());
        match component {
            Component::Prefix(_) | Component::RootDir => continue,
            Component::Normal(name) if valid_name(name.to_str().unwrap_or_default()) => {}
            _ => bail!(UNSAFE_DIR),
        }
        ensure_dir(&root)?;
        ensure!(
            !root.join(STATE_DIR).try_exists()?
                && !root.join("FallenOfTheWild.exe").try_exists()?
                && (active.is_none() || Some(root.canonicalize()?.as_path()) != active),
            UNSAFE_DIR
        );
    }
    Ok(root)
}

fn valid_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or_default().trim_end();
    let reserved_port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n));
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || "<>:\"|?*/\\".contains(c))
        && !matches!(stem, "CON" | "CONIN$" | "CONOUT$" | "NUL" | "AUX" | "PRN")
        && !reserved_port
        && !is_user_data(name)
        && !name.eq_ignore_ascii_case(STATE_DIR)
        && !upper.ends_with(".FOTWPART")
}

// Never use a prior staging index as an authority for removal or trust.
// An extra DLL, a directory junction or a hard-linked partial must stop the
// transfer before any writer opens that tree.
fn audit(stage: &Path, manifest: &Manifest, complete: bool) -> Result<()> {
    let mut files = HashSet::from([format!("{STATE_DIR}/installed.json")]);
    let mut dirs = HashSet::from([STATE_DIR.to_owned()]);
    if !complete {
        files.insert(format!("{STATE_DIR}/installed.tmp"));
    }
    for f in &manifest.files {
        let path = f.path.to_lowercase();
        if !complete {
            files.insert(format!("{path}.fotwpart"));
        }
        for (index, _) in path.match_indices('/') {
            dirs.insert(path[..index].to_owned());
        }
        files.insert(path);
    }
    ensure!(files.is_disjoint(&dirs), BAD_PACKAGE);
    let mut todo = vec![stage.to_owned()];
    while let Some(dir) = todo.pop() {
        for entry in fs::read_dir(dir)? {
            let item = entry?.path();
            let rel = item
                .strip_prefix(stage)?
                .to_str()
                .ok_or_else(|| anyhow!(UNSAFE_DIR))?
                .replace('\\', "/")
                .to_lowercase();
            let meta = fs::symlink_metadata(&item)?;
            ensure!(!linked(&meta), UNSAFE_DIR);
            if meta.is_dir() {
                ensure!(dirs.contains(&rel), UNSAFE_DIR);
                todo.push(item);
            } else {
                ensure!(
                    meta.is_file() && files.contains(&rel) && single_link(&item)?,
                    UNSAFE_DIR
                );
                if rel.starts_with(".fotw/") {
                    ensure!(meta.len() <= 32 * 1024 * 1024, UNSAFE_DIR);
                }
            }
        }
    }
    Ok(())
}

fn remaining_space(root: &Path, plan: &Plan) -> Result<u64> {
    // Includes slack for the index, directory entries and final atomic switch.
    let mut needed = 4 * 1024 * 1024u64 + plan.download.len() as u64 * 4096;
    for file in &plan.download {
        let part = root.join(format!("{}.fotwpart", file.path));
        let have = match part.metadata() {
            Ok(m) if m.len() <= file.size => m.len(),
            Ok(_) => 0,
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        };
        needed = needed
            .checked_add(file.size - have)
            .ok_or_else(|| anyhow!(BAD_PACKAGE))?;
    }
    Ok(needed)
}

// Do not follow links even for optional seed data. Failure to read an old
// object is harmless: the normal download path remains available.
fn old_file(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for component in relative.split('/') {
        path.push(component);
        if linked(&path.symlink_metadata().ok()?) {
            return None;
        }
    }
    (path.is_file() && single_link(&path).ok()?).then_some(path)
}

fn old_index(active: Option<&Path>) -> Option<Installed> {
    let path = old_file(active?, ".fotw/installed.json")?;
    if path.metadata().ok()?.len() > 32 * 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

async fn seed(old: &Path, root: &Path, stage: &Path, file: &FileEntry) -> Result<bool> {
    if stage.join(format!("{}.fotwpart", file.path)).try_exists()? {
        return Ok(false);
    }
    let Some(source) = old_file(old, &file.path) else {
        return Ok(false);
    };
    if source.metadata().ok().map(|m| m.len()) != Some(file.size)
        || fotw_core::hash_file(&source, &mut |_| {})
            .await
            .ok()
            .as_ref()
            != Some(&file.sha256)
    {
        return Ok(false);
    }
    let Ok(input) = tokio::fs::File::open(source).await else {
        return Ok(false);
    };

    // Never hard-link an old version. Use a private file outside the staged
    // tree so a crash cannot leave an unknown file in a resumable package.
    let (writer, tmp) = tempfile::NamedTempFile::new_in(root)?.into_parts();
    let mut output = tokio::fs::File::from_std(writer);
    let mut input = input.take(file.size);
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let Ok(count) = input.read(&mut buffer).await else {
            return Ok(false);
        };
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count]).await?;
    }
    output.flush().await?;
    drop(output);
    if format!("{:x}", hash.finalize()) != file.sha256 {
        return Ok(false);
    }
    let target = stage.join(&file.path);
    fs::create_dir_all(target.parent().ok_or_else(|| anyhow!(BAD_PACKAGE))?)?;
    tmp.persist(target).map_err(|e| e.error)?;
    Ok(true)
}

async fn scan(
    root: &Path,
    m: &Manifest,
    label: &str,
    report: &mut (impl FnMut(&Progress) + Send),
) -> Result<Plan> {
    let mut progress = Progress {
        total: m.total_size(),
        file: label.to_owned(),
        ..Progress::default()
    };
    report(&progress);
    let mut last = Instant::now();
    let mut plan = make_plan(root, m, true, &mut |count| {
        progress.done += count;
        if last.elapsed() >= Duration::from_millis(250) {
            report(&progress);
            last = Instant::now();
        }
    })
    .await?;
    // The local index is untrusted. Removal is never part of a preview update.
    plan.remove.clear();
    Ok(plan)
}

struct Transfer<'a> {
    library: &'a Path,
    id: &'a str,
    existing: Option<&'a Path>,
    client: &'a Client,
    manifest: &'a Manifest,
    stop: Arc<AtomicBool>,
}

impl Transfer<'_> {
    async fn run(
        &self,
        mut report: impl FnMut(&Progress) + Send,
        available: impl FnOnce(&Path) -> io::Result<u64> + Send,
        before_rename: impl FnOnce(&Path) -> Result<()> + Send,
    ) -> Result<Option<PathBuf>> {
        let m = self.manifest;
        m.validate().map_err(|_| anyhow!(BAD_PACKAGE))?;
        let mut size = 0u64;
        for f in &m.files {
            ensure!(f.path.split('/').all(valid_name), BAD_PACKAGE);
            size = size
                .checked_add(f.size)
                .ok_or_else(|| anyhow!(BAD_PACKAGE))?;
        }
        ensure!(
            size > 0 && m.files.iter().any(|f| f.path == m.exe && f.size > 0),
            BAD_PACKAGE
        );

        let active = self.existing.and_then(|path| path.canonicalize().ok());
        let root = game_root(self.library, self.id, active.as_deref())?;
        let lock_path = root.join(".transfer.lock");
        match fs::symlink_metadata(&lock_path) {
            Ok(meta) => ensure!(
                meta.is_file() && !linked(&meta) && single_link(&lock_path)?,
                UNSAFE_DIR
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let lock = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        lock.try_lock_exclusive()
            .map_err(|_| anyhow!("Загрузка уже запущена. Дождитесь её завершения."))?;

        // Resume only this exact source/version/file set. Do not interpolate
        // a remotely supplied version or executable name into the workspace.
        let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(m)?));
        let stage = root.join(format!(".pending-{}", &digest[..32]));
        ensure_dir(&stage)?;
        if let Some(old) = &active {
            ensure!(!old.starts_with(stage.canonicalize()?), UNSAFE_DIR);
        }
        audit(&stage, m, false)?;
        let plan = scan(&stage, m, "Проверка загрузки", &mut report).await?;
        let required = remaining_space(&stage, &plan)?;
        let free = available(&stage)?;
        ensure!(
            free >= required,
            "{NO_SPACE} Нужно {} МиБ, доступно {} МиБ.",
            required.div_ceil(1024 * 1024),
            free / (1024 * 1024)
        );

        let mut fetch = Plan::default();
        let prior = old_index(active.as_deref());
        let mut copy = Progress {
            total: plan.download_bytes,
            count: plan.download.len(),
            ..Progress::default()
        };
        for file in plan.download {
            if self.stop.load(Ordering::Acquire) {
                return Ok(None);
            }
            copy.index += 1;
            // A manually recovered installation can have no on-disk index.
            // Treat the index only as an optimization. seed() independently
            // checks the actual bytes against the signed destination entry.
            if let Some(old) = &active {
                if prior
                    .as_ref()
                    .is_none_or(|index| index.files.get(&file.path) == Some(&file))
                {
                    copy.file = format!("Копирование {}", file.path);
                    report(&copy);
                    if seed(old, &root, &stage, &file).await? {
                        copy.done += file.size;
                        continue;
                    }
                }
            }
            fetch.download_bytes += file.size;
            fetch.download.push(file);
        }

        let finished = download_with_retry_limit(
            self.client,
            &stage,
            m,
            &fetch,
            self.stop.clone(),
            Some(2),
            |p| {
                if p.file.is_empty() {
                    return;
                }
                if p.retry.is_empty() {
                    report(p);
                } else {
                    let mut safe = p.clone();
                    safe.retry = "Связь прервалась. Повторяем загрузку…".to_owned();
                    report(&safe);
                }
            },
        )
        .await
        .map_err(transfer_error)?;
        if !finished || self.stop.load(Ordering::Acquire) {
            return Ok(None);
        }

        audit(&stage, m, true)?;
        let remaining = scan(&stage, m, "Проверка файлов", &mut report).await?;
        ensure!(remaining.download.is_empty(), BAD_HASH);
        let installed = Installed::load(&stage);
        ensure!(
            installed.version.as_ref() == Some(&m.version)
                && installed.exe.as_ref() == Some(&m.exe)
                && installed.args == m.args
                && installed.files.len() == m.files.len()
                && m.files
                    .iter()
                    .all(|f| installed.files.get(&f.path) == Some(f)),
            BAD_PACKAGE
        );
        if self.stop.load(Ordering::Acquire) {
            return Ok(None);
        }

        audit(&stage, m, true)?;
        // A new empty slot on the same volume. No replacement, backup cleanup,
        // player-data migration or mutation of the caller's current pointer.
        let slot = tempfile::Builder::new()
            .prefix("build-")
            .tempdir_in(root)?
            .keep();
        let target = slot.join("game");
        // Persist the recovery path while the complete transfer still has
        // its deterministic pending location. Keep this interval synchronous.
        if let Err(error) = before_rename(&target).and_then(|_| {
            fs::rename(&stage, &target)?;
            Ok(())
        }) {
            // Only our newly allocated, empty slot can be removed. Never walk
            // the candidate tree or delete a partial on a failed commit.
            let _ = fs::remove_dir(&slot);
            return Err(error);
        }
        Ok(Some(target))
    }
}

/// The caller must pass a signature-verified manifest bound to this game and
/// channel. Some(path) is a complete candidate, None is a resumable pause.
pub async fn stage(
    library: &Path,
    game_id: &str,
    existing: Option<&Path>,
    client: &Client,
    manifest: &Manifest,
    stop: Arc<AtomicBool>,
    report: impl FnMut(&Progress) + Send,
) -> Result<Option<PathBuf>> {
    stage_with_target(
        library,
        game_id,
        existing,
        client,
        manifest,
        stop,
        report,
        |_| Ok(()),
    )
    .await
}

/// Like stage(), with a synchronous pre-commit hook for the caller's journal.
/// The hook receives the final, not-yet-created game path after all checks.
/// An error keeps the resumable staging directory intact. A recorded target
/// need not exist after a crash. Revalidate it before attempting activation.
#[allow(clippy::too_many_arguments)]
pub async fn stage_with_target(
    library: &Path,
    game_id: &str,
    existing: Option<&Path>,
    client: &Client,
    manifest: &Manifest,
    stop: Arc<AtomicBool>,
    report: impl FnMut(&Progress) + Send,
    before_rename: impl FnOnce(&Path) -> Result<()> + Send,
) -> Result<Option<PathBuf>> {
    if stop.load(Ordering::Acquire) {
        return Ok(None);
    }
    let job = Transfer {
        library,
        id: game_id,
        existing,
        client,
        manifest,
        stop: stop.clone(),
    };
    let paused = async {
        while !stop.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    };
    tokio::select! {
        biased;
        outcome = job.run(report, |dir| fs2::available_space(dir), before_rename) => {
            outcome.map_err(|e| match e.downcast_ref::<io::Error>() {
                Some(err) => disk_error(err),
                None => e,
            })
        }
        _ = paused => Ok(None),
    }
}

#[cfg(test)]
#[path = "download_tests.rs"]
mod tests;

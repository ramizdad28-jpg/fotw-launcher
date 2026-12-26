//! Preserve the original physical Saved directory when a user explicitly
//! activates a new, already verified build. No save file is opened, copied,
//! moved or removed. The only write is a new NTFS junction in the new build.

use anyhow::{anyhow, ensure, Result};
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

const PROJECT: &str = "FallenOfTheWild";
const ACCESS: &str =
    "Не удалось проверить сохранения. Подключите исходный диск и проверьте доступ к папке Saved.";
const UNSAFE: &str = "Обнаружена неподтверждённая ссылка или подмена папки сохранений. Верните исходную папку Saved.";
const UNKNOWN: &str = "Найдена другая папка Saved. Смена версии приостановлена, чтобы не потерять доступ к сохранениям.";
const TARGET: &str = "Папка обновления не изолирована или уже содержит сохранения. Выберите другую папку для установки.";
const LINK: &str = "Windows не удалось подключить сохранения. Выберите локальный диск NTFS и повторите обновление.";

fn named(path: &Path, name: &str) -> bool {
    path.file_name()
        .is_some_and(|p| p.eq_ignore_ascii_case(name))
}

fn project_save(p: &Path) -> bool {
    named(p, "Saved") && p.parent().is_some_and(|d| named(d, PROJECT))
}

fn physical(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute()
            && path.parent().is_some()
            && !path.components().any(|c| matches!(c, Component::ParentDir)),
        UNSAFE
    );
    #[cfg(windows)]
    {
        use std::path::Prefix;
        ensure!(
            matches!(path.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
            UNSAFE
        );
    }
    let parts: Vec<_> = path.ancestors().collect();
    for dir in parts.into_iter().rev() {
        let md = fs::symlink_metadata(dir).map_err(|_| anyhow!(ACCESS))?;
        ensure!(md.is_dir() && !native::reparse(&md), UNSAFE);
    }
    path.canonicalize().map_err(|_| anyhow!(ACCESS))
}

fn separate(a: &Path, b: &Path) -> bool {
    // All callers pass canonical paths. Component comparisons avoid confusing
    // sibling folders such as Game and Game2 on case-insensitive volumes.
    let a = PathBuf::from(a.to_string_lossy().to_lowercase());
    let b = PathBuf::from(b.to_string_lossy().to_lowercase());
    !a.starts_with(&b) && !b.starts_with(&a)
}

fn open_dir(p: &Path) -> Result<(File, fs::ReadDir)> {
    let lease = native::guard(p)?;
    let dir = fs::read_dir(p).map_err(|_| anyhow!(ACCESS))?;
    Ok((lease, dir))
}

// Inspect names and attributes only. A Saved entry is returned before following
// it. Its target is checked separately, including every nested reparse point.
fn walk(root: &Path, collect: bool) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut stack = vec![open_dir(root)?];
    while let Some((_, entries)) = stack.last_mut() {
        let Some(next) = entries.next() else {
            stack.pop();
            continue;
        };
        let path = next.map_err(|_| anyhow!(ACCESS))?.path();
        if collect && named(&path, "Saved") {
            found.push(path);
            continue;
        }
        let md = fs::symlink_metadata(&path).map_err(|_| anyhow!(ACCESS))?;
        ensure!(!native::reparse(&md), UNSAFE);
        if md.is_dir() {
            stack.push(open_dir(&path)?);
        }
    }
    Ok(found)
}

fn inspect(
    root: &Path,
    game_id: &str,
    anchor: Option<&Path>,
    switching: bool,
) -> Result<Option<PathBuf>> {
    let mut original = None;
    for saved in walk(root, true)? {
        let known = game_id == "fotw"
            && project_save(&saved)
            && saved.parent().and_then(Path::parent) == Some(root);
        if !known {
            ensure!(!switching, UNKNOWN);
            walk(&physical(&saved)?, false)?;
            continue;
        }
        ensure!(original.is_none(), UNSAFE);
        let target = match anchor {
            None => physical(&saved)?,
            Some(a) => {
                let target = physical(a)?;
                ensure!(project_save(&target) && separate(root, &target), UNSAFE);
                // Compare the raw mount-point record. Canonicalizing a foreign
                // link first could traverse a network path or mask a chain.
                native::matches(&saved, &target)?;
                target
            }
        };
        walk(&target, false)?;
        original = Some(target);
    }
    ensure!(anchor.is_none() || original.is_some(), UNSAFE);
    Ok(original)
}

/// Verify even when the previous settings do not mention an anchor. An
/// unrecorded junction is never adopted from a user-selected installation.
pub fn verify(root: &Path, game_id: &str, anchor: Option<&Path>) -> Result<()> {
    inspect(&physical(root)?, game_id, anchor, false)?;
    Ok(())
}

/// Seal this identity together with game ID, active root and anchor path in
/// RAMVERIC Launcher settings, and compare it before launching or updating again.
pub fn identity(anchor: &Path) -> Result<String> {
    let dir = physical(anchor)?;
    ensure!(project_save(&dir), UNSAFE);
    native::identity(&native::guard(&dir)?)
}

fn new_build(path: &Path, game_id: &str) -> bool {
    let Some(build) = path.parent() else {
        return false;
    };
    let Some(game) = build.parent() else {
        return false;
    };
    named(path, "game")
        && build
            .file_name()
            .and_then(|b| b.to_str())
            .and_then(|b| b.strip_prefix("build-"))
            .is_some_and(|suffix| !suffix.is_empty())
        && named(game, game_id)
        && game.parent().is_some_and(|p| named(p, "RAMVERIC Games"))
}

/// Explicit updates only, after signature/content verification and before
/// switching settings. On any failure, keep the old active installation.
/// Never clean up through the new junction, even if persisting settings fails.
pub fn connect(
    old: &Path,
    new: &Path,
    game_id: &str,
    previous: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let old = physical(old)?;
    let new = physical(new)?;
    ensure!(new_build(&new, game_id) && separate(&old, &new), TARGET);
    let (_old, _new) = (native::guard(&old)?, native::guard(&new)?);
    let present = walk(&new, true)?;
    let Some(anchor) = inspect(&old, game_id, previous, true)? else {
        ensure!(present.is_empty(), TARGET);
        return Ok(None);
    };
    // A previous attempt may have completed the junction but failed to save
    // settings. Only accept that exact, direct connection to the same target.
    if !present.is_empty() {
        ensure!(
            present.len() == 1 && present[0] == new.join(PROJECT).join("Saved"),
            TARGET
        );
        ensure!(
            inspect(&new, game_id, Some(&anchor), true)? == Some(anchor.clone()),
            TARGET
        );
        return Ok(Some(anchor));
    }
    ensure!(separate(&new, &anchor), TARGET);
    let _original = native::guard(&anchor)?;
    let project = new.join(PROJECT);
    let _project = native::guard(&project)?;
    let link = project.join("Saved");
    native::create(&link, &anchor)?;
    // Every generation links straight to the first physical directory.
    verify(&new, game_id, Some(&anchor))?;
    Ok(Some(anchor))
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::mem::MaybeUninit;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::{
        Ioctl::{FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT},
        IO::DeviceIoControl,
    };

    const FLAGS: u32 = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;
    const MAX_RECORD: usize = 16 * 1024;
    const MOUNT_POINT: u32 = 0xA000_0003;

    pub(super) fn reparse(md: &fs::Metadata) -> bool {
        md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    pub(super) fn guard(path: &Path) -> Result<File> {
        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FLAGS)
            .open(path)
            .map_err(|_| anyhow!(ACCESS))?;
        let md = file.metadata().map_err(|_| anyhow!(ACCESS))?;
        ensure!(md.is_dir() && !reparse(&md), UNSAFE);
        Ok(file)
    }

    pub(super) fn identity(dir: &File) -> Result<String> {
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: dir stays open and the OS initializes info on success.
        let info = unsafe {
            ensure!(
                GetFileInformationByHandle(dir.as_raw_handle(), info.as_mut_ptr()) != 0,
                ACCESS
            );
            info.assume_init()
        };
        Ok(format!(
            "{:08x}-{:08x}{:08x}-{:08x}{:08x}",
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
            info.ftCreationTime.dwHighDateTime,
            info.ftCreationTime.dwLowDateTime
        ))
    }

    // Microsoft REPARSE_DATA_BUFFER, MountPointReparseBuffer variant.
    // The four offsets/lengths are in bytes, excluding UTF-16 terminators.
    // https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_reparse_data_buffer
    fn record(target: &Path) -> Result<Vec<u8>> {
        let path = target.to_str().ok_or_else(|| anyhow!(UNSAFE))?;
        let path = path.strip_prefix(r"\\?\").unwrap_or(path);
        ensure!(path.as_bytes().get(1..3) == Some(&b":\\"[..]), UNSAFE);
        let encode = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
        };
        let nt = encode(&format!(r"\??\{path}"));
        let label = encode(path);
        let size = 8 + nt.len() + 2 + label.len() + 2;
        ensure!(size + 8 <= MAX_RECORD, LINK);
        let mut bytes = MOUNT_POINT.to_le_bytes().to_vec();
        for word in [size, 0, 0, nt.len(), nt.len() + 2, label.len()] {
            bytes.extend_from_slice(&(word as u16).to_le_bytes());
        }
        bytes.extend_from_slice(&nt);
        bytes.extend_from_slice(&[0, 0]);
        bytes.extend_from_slice(&label);
        bytes.extend_from_slice(&[0, 0]);
        Ok(bytes)
    }

    pub(super) fn create(link: &Path, target: &Path) -> Result<()> {
        let data = record(target)?;
        // create_dir fails if anything, including a dangling link, exists.
        fs::create_dir(link).map_err(|_| anyhow!(LINK))?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .custom_flags(FLAGS)
            .open(link)
            .map_err(|_| anyhow!(LINK))?;
        let md = file.metadata().map_err(|_| anyhow!(LINK))?;
        ensure!(md.is_dir() && !reparse(&md), UNSAFE);
        let mut returned = 0;
        // SAFETY: synchronous call, the file and bounded input buffer stay
        // live until it completes. No output buffer or overlapped structure.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                data.len() as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        };
        ensure!(ok != 0, LINK);
        Ok(())
    }

    pub(super) fn matches(link: &Path, target: &Path) -> Result<()> {
        let expected = record(target)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FLAGS)
            .open(link)
            .map_err(|_| anyhow!(UNSAFE))?;
        let mut out = vec![0u8; MAX_RECORD];
        let mut n = 0;
        // SAFETY: synchronous call, output is limited to the backing Vec.
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_GET_REPARSE_POINT,
                null(),
                0,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut n,
                null_mut(),
            )
        };
        ensure!(
            ok != 0 && out.get(..n as usize) == Some(expected.as_slice()),
            UNSAFE
        );
        Ok(())
    }
}

#[cfg(not(windows))]
mod native {
    use super::*;
    pub(super) fn reparse(md: &fs::Metadata) -> bool {
        md.file_type().is_symlink()
    }
    pub(super) fn guard(path: &Path) -> Result<File> {
        let md = fs::symlink_metadata(path).map_err(|_| anyhow!(ACCESS))?;
        ensure!(md.is_dir() && !reparse(&md), UNSAFE);
        File::open(path).map_err(|_| anyhow!(ACCESS))
    }
    pub(super) fn identity(_: &File) -> Result<String> {
        Err(anyhow!(LINK))
    }
    pub(super) fn create(_: &Path, _: &Path) -> Result<()> {
        Err(anyhow!(LINK))
    }
    pub(super) fn matches(_: &Path, _: &Path) -> Result<()> {
        Err(anyhow!(UNSAFE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{tempdir, TempDir};

    fn build(base: &Path, id: &str, suffix: &str) -> PathBuf {
        let path = base
            .join("RAMVERIC Games")
            .join(id)
            .join(format!("build-{suffix}"))
            .join("game");
        fs::create_dir_all(path.join(PROJECT)).unwrap();
        path
    }

    fn folder(root: &Path) -> PathBuf {
        root.join(PROJECT).join("Saved")
    }

    fn fixture() -> (TempDir, PathBuf, PathBuf, PathBuf) {
        let tmp = tempdir().unwrap();
        let old = tmp.path().join("Игра & пользователь (FOTW)");
        fs::create_dir_all(old.join(PROJECT)).unwrap();
        let new = build(tmp.path(), "fotw", "first");
        let anchor = folder(&old);
        (tmp, old, new, anchor)
    }

    #[test]
    fn no_saved_requires_no_link_or_writes() {
        let (_tmp, old, new, anchor) = fixture();
        assert_eq!(connect(&old, &new, "fotw", None).unwrap(), None);
        verify(&new, "fotw", None).unwrap();
        assert!(!anchor.exists() && !folder(&new).exists());
    }

    #[test]
    fn rejects_other_layouts_and_preexisting_destination() {
        let (tmp, old, new, anchor) = fixture();
        fs::create_dir_all(&anchor).unwrap();
        fs::write(anchor.join("slot.sav"), b"keep").unwrap();
        let unsupported = build(tmp.path(), "other", "other");
        assert!(connect(&old, &unsupported, "other", None).is_err());
        assert!(connect(&old, &old, "fotw", None).is_err());
        let nested = build(&old, "fotw", "nested");
        assert!(connect(&old, &nested, "fotw", None).is_err());
        let extra = old.join("Engine").join("Saved");
        fs::create_dir_all(&extra).unwrap();
        assert!(connect(&old, &new, "fotw", None).is_err());
        assert!(!folder(&new).exists());
        fs::remove_dir(&extra).unwrap();
        fs::create_dir(folder(&new)).unwrap();
        let other = folder(&new).join("other.sav");
        fs::write(&other, b"preserve").unwrap();
        assert!(connect(&old, &new, "fotw", None).is_err());
        assert_eq!(fs::read(other).unwrap(), b"preserve");
        assert_eq!(fs::read(anchor.join("slot.sav")).unwrap(), b"keep");
    }

    #[cfg(windows)]
    #[test]
    fn windows_two_updates_share_one_physical_folder_without_chaining() {
        let (tmp, old, new, original) = fixture();
        let next = build(tmp.path(), "fotw", "second");
        fs::create_dir(&original).unwrap();
        fs::write(original.join("slot.sav"), b"player").unwrap();
        let id = identity(&original).unwrap();
        let anchor = connect(&old, &new, "fotw", None).unwrap().unwrap();
        assert_eq!(anchor, original.canonicalize().unwrap());
        // Retrying after a failed settings write must neither create a second
        // link nor adopt a different save folder.
        assert_eq!(
            connect(&old, &new, "fotw", None).unwrap(),
            Some(anchor.clone())
        );
        assert_eq!(identity(&anchor).unwrap(), id);
        assert!(verify(&new, "fotw", None).is_err());
        verify(&new, "fotw", Some(&anchor)).unwrap();
        let second = connect(&new, &next, "fotw", Some(&anchor))
            .unwrap()
            .unwrap();
        assert_eq!(second, anchor);
        native::matches(&folder(&new), &anchor).unwrap();
        native::matches(&folder(&next), &anchor).unwrap();
        assert!(!native::reparse(&fs::symlink_metadata(&original).unwrap()));
        assert_eq!(fs::read(folder(&next).join("slot.sav")).unwrap(), b"player");
        // Simulate a game save in the disposable fixture, never real data.
        fs::write(folder(&next).join("game.sav"), b"progress").unwrap();
        assert_eq!(fs::read(original.join("game.sav")).unwrap(), b"progress");
        assert_eq!(fs::read(original.join("slot.sav")).unwrap(), b"player");
        assert_eq!(identity(&anchor).unwrap(), id);
    }

    #[cfg(windows)]
    #[test]
    fn windows_refuses_replaced_targets_chains_and_unknown_links() {
        let (tmp, old, new, original) = fixture();
        let next = build(tmp.path(), "fotw", "second");
        fs::create_dir(&original).unwrap();
        let anchor = connect(&old, &new, "fotw", None).unwrap().unwrap();
        let id = identity(&anchor).unwrap();
        let other = folder(&tmp.path().join("Elsewhere"));
        fs::create_dir_all(&other).unwrap();
        assert!(verify(&new, "fotw", Some(&other)).is_err());
        assert!(connect(&new, &next, "fotw", Some(&other)).is_err());
        assert!(!folder(&next).exists());
        // A chain that resolves to the same folder is still not authorized.
        let via = physical(&new).unwrap().join(PROJECT).join("Saved");
        native::create(&folder(&next), &via).unwrap();
        assert!(verify(&next, "fotw", Some(&anchor)).is_err());
        assert!(verify(&next, "fotw", Some(&via)).is_err());
        fs::rename(&original, original.with_file_name("Backup")).unwrap();
        assert!(verify(&new, "fotw", Some(&anchor)).is_err());
        fs::create_dir(&original).unwrap();
        assert_ne!(identity(&original).unwrap(), id);
    }

    #[cfg(windows)]
    #[test]
    fn windows_nested_junction_in_save_data_blocks_activation() {
        let (tmp, old, new, original) = fixture();
        fs::create_dir(&original).unwrap();
        let outside = tmp.path().join("Outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("untouched"), b"original").unwrap();
        native::create(&original.join("Nested"), &physical(&outside).unwrap()).unwrap();
        assert!(verify(&old, "fotw", None).is_err());
        assert!(connect(&old, &new, "fotw", None).is_err());
        assert!(!folder(&new).exists());
        assert_eq!(fs::read(outside.join("untouched")).unwrap(), b"original");
    }
}

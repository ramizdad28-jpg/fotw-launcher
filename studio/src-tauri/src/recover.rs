//! Recover a missing FOTW 0.0.7 index without network access or game-folder
//! writes. This allow-list contains paths and lengths, never trusted hashes.
//! Only the complete index pin authorizes the bytes measured here.

use crate::install;
use anyhow::{anyhow, ensure, Result};
use fotw_core::{check_rel_path, is_user_data, FileEntry, Installed, Progress};
use std::collections::BTreeSet;
use std::fs::File;
use std::path::Path;

const INVENTORY: &str = include_str!("../../fotw-0.0.7-files.json");
const EXE: &str = "FallenOfTheWild.exe";
const INVALID: &str = "Не удалось проверить состав файлов FOTW. Выберите полную установку игры.";
const READ: &str = "Не удалось прочитать файлы FOTW. Проверьте подключение диска и права доступа.";
const SHARED: &str = "Вместо файла игры найдена жёсткая ссылка. Выберите исходную папку игры.";

/// Metadata only. Deny network paths and indirect directories before opening
/// anything in the selected folder. Never treat a corrupt index as absent.
pub fn needed(root: &Path) -> Result<bool> {
    ensure!(
        !root
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case("Saved")),
        "Укажите корневую папку игры с FallenOfTheWild.exe."
    );
    install::missing_index(root)
}

fn template(inventory: &str) -> Result<Installed> {
    let rows: Vec<(String, u64)> = serde_json::from_str(inventory).map_err(|_| anyhow!(INVALID))?;
    let mut index = Installed {
        version: Some("0.0.7".to_owned()),
        exe: Some(EXE.to_owned()),
        ..Default::default()
    };
    let mut seen = BTreeSet::new();
    for (path, size) in rows {
        ensure!(
            size > 0
                && check_rel_path(&path).is_ok()
                && !is_user_data(&path)
                && seen.insert(path.to_lowercase()),
            INVALID
        );
        index.files.insert(
            path.clone(),
            FileEntry {
                path,
                size,
                sha256: String::new(),
            },
        );
    }
    ensure!(index.files.contains_key(EXE), INVALID);
    Ok(index)
}

fn check_links(file: &File) -> Result<()> {
    let md = file.metadata().map_err(|_| anyhow!(READ))?;
    if md.is_dir() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: the live file handle initializes info on success.
        let info = unsafe {
            ensure!(
                GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) != 0,
                READ
            );
            info.assume_init()
        };
        ensure!(info.nNumberOfLinks == 1, SHARED);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(md.nlink() == 1, SHARED);
    }
    Ok(())
}

// Keep the incomplete template private. All lengths, paths, link counts and
// file types must match before the first byte is hashed. No directory walk.
async fn measure(
    root: &Path,
    index: &mut Installed,
    report: &mut (impl FnMut(&Progress) + Send),
) -> Result<(Vec<File>, install::Verification)> {
    let (path, files) = (root.to_owned(), index.clone());
    let leases = tokio::task::spawn_blocking(move || -> Result<_> {
        ensure!(
            needed(&path)?,
            "В папке уже есть индекс. Повторите выбор папки."
        );
        let leases = install::recovery_locks(path, files)?;
        for file in &leases {
            check_links(file)?;
        }
        Ok(leases)
    })
    .await
    .map_err(|_| anyhow!(READ))??;
    let mut verification = install::Verification::start(index, true, report)?;
    for file in index.files.values_mut() {
        file.sha256 = verification.digest(&root.join(&file.path), report).await?;
    }
    Ok((leases, verification))
}

/// The caller stores this result only in RAMVERIC Launcher's private settings. On every
/// later use verify_recovered and launch_recovered re-check the full pin.
pub async fn index(root: &Path) -> Result<Installed> {
    index_progress(root, &mut |_| {}).await
}

pub async fn index_progress(
    root: &Path,
    report: &mut (impl FnMut(&Progress) + Send),
) -> Result<Installed> {
    let mut index = template(INVENTORY)?;
    let (_leases, verification) = measure(root, &mut index, report).await?;
    install::require_pin(&index)?;
    verification.finish(report)?;
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;
    use tempfile::tempdir;

    const MINI: &str = r#"[["FallenOfTheWild.exe",4],["Content/Test.pak",7]]"#;

    #[test]
    fn reviewed_inventory_has_all_original_lengths() {
        let t = template(INVENTORY).unwrap();
        assert_eq!(t.files.len(), 44);
        assert_eq!(t.files.values().map(|f| f.size).sum::<u64>(), 5_087_519_962);
        assert_eq!(t.files[EXE].size, 174_080);
        assert_eq!(
            t.files["FallenOfTheWild/Binaries/Win64/FallenOfTheWild.exe"].size,
            304_089_088
        );
        assert!(t.files.values().all(|f| f.sha256.is_empty()));
        assert!(install::require_pin(&t).is_err());
    }

    #[test]
    fn no_user_data_duplicates_or_traversal_in_inventory() {
        for extra in [
            "Saved/slot",
            "game/sAvEd/test",
            "../other",
            "FALLENOFTHEWILD.EXE",
            ".fotw/state",
        ] {
            let input = serde_json::json!([[EXE, 1], [extra, 2]]);
            assert!(template(&input.to_string()).is_err());
        }
    }

    #[tokio::test]
    async fn malformed_local_index_is_not_bypassed() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        assert!(needed(root).unwrap_err().to_string().contains(EXE));
        fs::write(root.join(EXE), b"demo").unwrap();
        assert!(needed(root).unwrap());
        fs::create_dir(root.join(".fotw")).unwrap();
        let state = root.join(".fotw").join("installed.json");
        fs::write(&state, b"{").unwrap();
        assert!(!needed(root).unwrap());
        assert!(index(root).await.is_err());
        assert_eq!(fs::read(state).unwrap(), b"{");
    }

    #[tokio::test]
    async fn recovery_measures_only_known_files_and_rejects_unpinned_cache() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("Моя игра");
        fs::create_dir_all(root.join("Content")).unwrap();
        fs::write(root.join(EXE), b"demo").unwrap();
        let data = root.join("Content").join("Test.pak");
        let save = root.join("Saved").join("slot.sav");
        fs::create_dir(root.join("Saved")).unwrap();
        fs::write(&save, b"private").unwrap();
        fs::write(root.join("unrelated.dat"), b"unrelated").unwrap();
        let mut t = template(MINI).unwrap();
        assert!(measure(&root, &mut t, &mut |_| {}).await.is_err());
        fs::write(&data, b"bad").unwrap();
        assert!(measure(&root, &mut t, &mut |_| {}).await.is_err());
        assert!(t.files.values().all(|f| f.sha256.is_empty()));
        fs::write(&data, b"content").unwrap();
        let mut events = Vec::new();
        let (leases, verification) = measure(&root, &mut t, &mut |p| events.push(p.clone()))
            .await
            .unwrap();
        assert_eq!(events[0].done, 0);
        // Until the full pin matches, reporting a successful finish is forbidden.
        assert!(events
            .iter()
            .all(|p| p.total == 11 && p.done < p.total && p.file == "Проверка файлов"));
        drop((leases, verification));
        assert_eq!(t.files.len(), 2);
        assert_eq!(
            t.files[EXE].sha256,
            format!("{:x}", Sha256::digest(b"demo"))
        );
        assert!(install::require_pin(&t).is_err());
        assert!(install::verify_recovered(&root, "fotw", &t, false)
            .await
            .is_err());
        t.args.push("--other".into());
        assert!(install::launch_recovered(&root, "fotw", &t).await.is_err());
        assert!(install::verify_recovered(&root, "other", &t, true)
            .await
            .is_err());
        assert!(!root.join(".fotw").exists());
        assert_eq!(fs::read(save).unwrap(), b"private");
    }

    #[tokio::test]
    async fn hardlinked_personal_data_is_rejected_before_hashing() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("Content")).unwrap();
        fs::create_dir(root.join("Saved")).unwrap();
        fs::write(root.join(EXE), b"demo").unwrap();
        let save = root.join("Saved").join("slot.sav");
        fs::write(&save, b"private").unwrap();
        fs::hard_link(&save, root.join("Content").join("Test.pak")).unwrap();
        let mut t = template(MINI).unwrap();
        let err = measure(root, &mut t, &mut |_| {}).await.unwrap_err();
        assert_eq!(err.to_string(), SHARED);
        assert!(t.files.values().all(|f| f.sha256.is_empty()));
        assert_eq!(fs::read(save).unwrap(), b"private");
    }

    #[cfg(windows)]
    #[test]
    fn rejects_unc_paths_and_junctions_before_checking_index() {
        use crate::saves;
        assert!(needed(Path::new(r"\\example.invalid\games")).is_err());
        let tmp = tempdir().unwrap();
        let old = tmp.path().join("old");
        let new = tmp.path().join("RAMVERIC Games/fotw/build-test/game");
        fs::create_dir_all(old.join("FallenOfTheWild/Saved")).unwrap();
        fs::create_dir_all(new.join("FallenOfTheWild")).unwrap();
        saves::connect(&old, &new, "fotw", None).unwrap();
        fs::rename(new.join("FallenOfTheWild/Saved"), new.join(".fotw")).unwrap();
        fs::write(new.join(EXE), b"demo").unwrap();
        assert!(needed(&new).is_err());
    }
}

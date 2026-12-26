//! All files are disposable test data. No player credential, auth server,
//! live game, old launcher settings or pre-existing save is used here.

use super::*;
use fotw_core::{generate_key, open_envelope, seal, FileEntry};
use tempfile::{tempdir, TempDir};

const EXE: &str = "FallenOfTheWild.exe";
const DLL: &str = "Binaries/Test.dll";
const DATA: &str = "Content/Test.pak";
const SAVE: &str = "FallenOfTheWild/Saved/SaveGames/slot.sav";

fn entry(path: &str, data: &[u8]) -> FileEntry {
    FileEntry {
        path: path.into(),
        size: data.len() as u64,
        sha256: format!("{:x}", Sha256::digest(data)),
    }
}

fn put(root: &Path, path: &str, bytes: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn fixture(exe: &[u8], args: &[&str]) -> (TempDir, PathBuf, Manifest) {
    let dir = tempdir().unwrap();
    let root = dir
        .path()
        .join("Игры RAMVERIC Preview/fotw/build-тест/game");
    for (path, data) in [
        (EXE, exe),
        (DLL, &b"library"[..]),
        (DATA, &b"content"[..]),
        (SAVE, &b"unchanged"[..]),
    ] {
        put(&root, path, data);
    }
    let manifest = Manifest {
        version: "fixture".into(),
        channel: "test".into(),
        created: String::new(),
        exe: EXE.into(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        news: vec![],
        files: vec![
            entry(EXE, exe),
            entry(DLL, b"library"),
            entry(DATA, b"content"),
            entry(SAVE, b"must be ignored"),
        ],
    };
    let (secret, public) = generate_key();
    let signed = seal(&secret, &manifest).unwrap();
    let trusted = open_envelope(&public, &signed).unwrap();
    from_manifest(&trusted).unwrap().save(&root).unwrap();
    (dir, root, trusted)
}

#[test]
fn pin_covers_sorted_file_metadata_and_arguments() {
    let mut index = Installed {
        version: Some("test".into()),
        exe: Some("x.exe".into()),
        args: vec!["arg".into()],
        ..Default::default()
    };
    for name in ["x.exe", "data"] {
        index.files.insert(
            name.into(),
            FileEntry {
                path: name.into(),
                size: 2,
                sha256: "ab".into(),
            },
        );
    }
    let canonical = br#"["test","x.exe",["arg"],[["data",2,"ab"],["x.exe",2,"ab"]]]"#;
    let digest = format!("{:x}", Sha256::digest(canonical));
    assert_eq!(fingerprint(&index).unwrap(), digest);
    index.args.clear();
    assert_ne!(fingerprint(&index).unwrap(), digest);
}

#[tokio::test]
async fn verifies_existing_and_unindexed_copies_read_only() {
    let (_dir, root, manifest) = fixture(b"program", &[]);
    let path = root.join(STATE_DIR).join("installed.json");
    let original = fs::read(&path).unwrap();
    let index = verify(&root, "fotw", Some(&manifest), true).await.unwrap();
    assert_eq!(index.exe.as_deref(), Some(EXE));
    assert_eq!(index.files.len(), 3);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(verify(&root, "fotw", None, false).await.is_err());
    assert!(verify(&root, "other", None, false).await.is_err());
    fs::remove_file(&path).unwrap();
    assert!(verify(&root, "fotw", None, false).await.is_err());
    verify(&root, "fotw", Some(&manifest), true).await.unwrap();
    assert!(!path.exists());
    assert_eq!(fs::read(root.join(SAVE)).unwrap(), b"unchanged");
}

#[tokio::test]
async fn bad_folder_exe_and_corrupt_index_are_actionable() {
    let (dir, root, manifest) = fixture(b"program", &[]);
    let invalid = dir.path().join("missing");
    assert!(verify(&invalid, "fotw", None, false).await.is_err());
    assert!(!invalid.exists());
    let wrong = verify(dir.path(), "fotw", None, false).await.unwrap_err();
    assert!(wrong.to_string().contains("FallenOfTheWild.exe"));
    let path = root.join(STATE_DIR).join("installed.json");
    fs::write(&path, b"{").unwrap();
    let error = verify(&root, "fotw", Some(&manifest), false)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), BAD_INDEX);
    assert_eq!(fs::read(&path).unwrap(), b"{");
    from_manifest(&manifest).unwrap().save(&root).unwrap();
    fs::remove_file(root.join(EXE)).unwrap();
    let error = verify(&root, "fotw", Some(&manifest), false)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), BAD_EXE);
    assert_eq!(fs::read(root.join(SAVE)).unwrap(), b"unchanged");
}

#[tokio::test]
async fn tampering_is_refused_even_when_local_hash_is_rewritten() {
    let (_dir, root, manifest) = fixture(b"program", &[]);
    for (name, original) in [(EXE, b"program"), (DLL, b"library")] {
        fs::write(root.join(name), b"changed").unwrap();
        let err = launch(&root, "fotw", Some(&manifest)).await.unwrap_err();
        assert!(err.to_string().contains("сумма"));
        let mut edited = from_manifest(&manifest).unwrap();
        edited.files.insert(name.into(), entry(name, b"changed"));
        edited.save(&root).unwrap();
        assert!(verify(&root, "fotw", Some(&manifest), false).await.is_err());
        assert!(verify(&root, "fotw", None, false).await.is_err());
        from_manifest(&manifest).unwrap().save(&root).unwrap();
        fs::write(root.join(name), original).unwrap();
    }
    let mut edited = from_manifest(&manifest).unwrap();
    edited.args.push("--other-program".into());
    edited.save(&root).unwrap();
    assert!(verify(&root, "fotw", Some(&manifest), false).await.is_err());
    let mut edited = from_manifest(&manifest).unwrap();
    edited.files.get_mut(EXE).unwrap().path = "../other.exe".into();
    edited.save(&root).unwrap();
    assert!(verify(&root, "fotw", Some(&manifest), false).await.is_err());
    assert_eq!(fs::read(root.join(SAVE)).unwrap(), b"unchanged");
}

#[tokio::test]
async fn rejects_changed_content_and_unlisted_code() {
    let (_dir, root, manifest) = fixture(b"program", &[]);
    fs::write(root.join(DATA), b"changed").unwrap();
    assert!(verify(&root, "fotw", Some(&manifest), true).await.is_err());
    fs::write(root.join(DATA), b"content").unwrap();
    for path in ["other.EXE", "Other/Plugins/extra.DLL"] {
        put(&root, path, b"unexpected");
        let err = verify(&root, "fotw", Some(&manifest), false)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), EXTRA_CODE);
        fs::remove_file(root.join(path)).unwrap();
    }
    verify(&root, "fotw", Some(&manifest), true).await.unwrap();
    assert_eq!(fs::read(root.join(SAVE)).unwrap(), b"unchanged");
}

#[tokio::test]
async fn validation_and_full_integrity_report_only_verified_byte_counts() {
    let (_dir, root, manifest) = fixture(b"program", &[]);
    for (deep, expected) in [(false, 14), (true, 21)] {
        let mut events = Vec::new();
        verify_progress(&root, "fotw", Some(&manifest), deep, &mut |p| {
            events.push(p.clone())
        })
        .await
        .unwrap();
        assert_eq!(events.first().unwrap().done, 0);
        assert_eq!(events.last().unwrap().done, expected);
        assert!(events
            .iter()
            .all(|p| p.total == expected && p.file == "Проверка файлов" && p.retry.is_empty()));
        assert!(events.windows(2).all(|pair| pair[0].done < pair[1].done));
    }
}

#[test]
fn verification_throttles_chunks_and_reserves_the_final_event() {
    let (_dir, _root, manifest) = fixture(b"program", &[]);
    let index = from_manifest(&manifest).unwrap();
    let mut counts = Vec::new();
    let mut report = |event: &Progress| counts.push(event.done);
    let mut verification = Verification::start(&index, true, &mut report).unwrap();
    // Set the clock explicitly instead of depending on disk speed or sleeping.
    verification.last = Instant::now() + Duration::from_secs(60);
    verification.advance(7, &mut report);
    verification.last = Instant::now() - Duration::from_secs(1);
    verification.advance(7, &mut report);
    verification.last = Instant::now() - Duration::from_secs(1);
    verification.advance(7, &mut report);
    verification.finish(&mut report).unwrap();
    assert_eq!(counts, [0, 14, 21]);
}

#[tokio::test]
async fn launch_rechecks_same_size_pak_after_successful_validation() {
    let (_dir, root, manifest) = fixture(b"program", &[]);
    verify(&root, "fotw", Some(&manifest), true).await.unwrap();
    fs::write(root.join(DATA), b"changed").unwrap();
    // The lightweight startup check still validates only code and sizes.
    verify(&root, "fotw", Some(&manifest), false).await.unwrap();
    let mut events = Vec::new();
    let error = launch_progress(&root, "fotw", Some(&manifest), &mut |p| {
        events.push(p.clone())
    })
    .await
    .unwrap_err();
    assert!(error.to_string().contains("Контрольная сумма"));
    assert_eq!(events[0].done, 0);
    assert!(events.iter().all(|p| p.done < p.total && p.total == 21));
    assert_eq!(fs::read(root.join(SAVE)).unwrap(), b"unchanged");
}

#[test]
fn windows_special_paths_are_not_launch_targets() {
    for name in [
        "../other.exe",
        "Saved/other.exe",
        "C:/other.exe",
        "bin/CON.exe",
        "other.exe:stream",
        "a/LPT1.dll",
        "aux .exe",
        "dir./bad.exe",
        "bin\\other.exe",
    ] {
        assert!(check_relative(name).is_err(), "{name}");
    }
}

#[cfg(any(windows, unix))]
#[tokio::test]
async fn rejects_directory_junctions_even_for_matching_files() {
    let (_dir, root, manifest) = fixture(b"program", &[]);
    fs::rename(root.join("Binaries"), root.join("Actual")).unwrap();
    #[cfg(windows)]
    {
        let status = Command::new("cmd.exe")
            .current_dir(&root)
            .args(["/d", "/c", "mklink", "/J", "Binaries", "Actual"])
            .status()
            .unwrap();
        assert!(status.success());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("Actual", root.join("Binaries")).unwrap();
    let error = verify(&root, "fotw", Some(&manifest), false)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), INDIRECT);
    assert_eq!(fs::read(root.join(SAVE)).unwrap(), b"unchanged");
}

#[cfg(windows)]
#[tokio::test]
async fn windows_offline_spawn_uses_verified_exe_args_and_working_directory() {
    // FINDSTR is a local, noninteractive Windows utility. A successful search
    // needs both the exact arguments and a marker in the expected CWD.
    let tool = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/findstr.exe");
    let bytes = fs::read(tool).unwrap();
    let (_dir, root, manifest) = fixture(&bytes, &["/x", "/c:preview-ok", "marker.txt"]);
    put(&root, "marker.txt", b"preview-ok\r\n");
    let checked = inspect(&root, "fotw", Some(&manifest), false, &mut |_| {})
        .await
        .unwrap();
    assert!(fs::write(root.join(EXE), b"replaced").is_err());
    assert!(fs::write(root.join(DLL), b"replaced").is_err());
    drop(checked);
    let mut events = Vec::new();
    let mut child = launch_progress(&root, "fotw", Some(&manifest), &mut |p| {
        events.push(p.clone())
    })
    .await
    .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(events.first().unwrap().done, 0);
    let last = events.last().unwrap();
    assert_eq!(last.total, bytes.len() as u64 + 14);
    assert_eq!(last.done, last.total);
    assert_eq!(fs::read(root.join(SAVE)).unwrap(), b"unchanged");
}

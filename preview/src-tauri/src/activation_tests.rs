//! Model an exit after the final rename but before updating settings. Uses
//! ephemeral test keys, a non-runnable stub and no production network access.
use super::*;
use crate::catalog::Package;
use fotw_core::{generate_key, seal, FileEntry, Installed, Manifest};
use sha2::{Digest, Sha256};
use std::fs;

fn version(folder: &Path, version: &str, body: &[u8]) -> Result<Manifest> {
    let exe = "FallenOfTheWild.exe".to_owned();
    fs::create_dir_all(folder.join("FallenOfTheWild/Content"))?;
    let mut files = Vec::new();
    for (name, data) in [
        (exe.as_str(), b"test stub; never run".as_slice()),
        ("FallenOfTheWild/Content/Data.pak", body),
    ] {
        fs::write(folder.join(name), data)?;
        files.push(FileEntry {
            path: name.to_owned(),
            sha256: format!("{:x}", Sha256::digest(data)),
            size: data.len() as u64,
        });
    }
    let m = Manifest {
        channel: "local".into(),
        version: version.into(),
        created: String::new(),
        exe,
        args: vec![],
        news: vec![],
        files,
    };
    Installed {
        version: Some(m.version.clone()),
        exe: Some(m.exe.clone()),
        args: vec![],
        files: m
            .files
            .iter()
            .map(|f| (f.path.clone(), f.clone()))
            .collect(),
    }
    .save(folder)?;
    Ok(m)
}

#[cfg(windows)]
async fn after_restart(damaged: bool, connected: bool) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let profile = tmp.path().join("profile");
    let app = Studio::new(profile.clone(), tmp.path().to_owned())?;
    let library = app.store.get().library;
    let old = tmp.path().join("installed");
    let new = library.join("RAMVERIC Preview/fotw/build-A68pf7/game");
    let first = version(&old, "1.0.0", b"before")?;
    let next = version(&new, "1.1.0", b"after!")?;
    let save = old.join("FallenOfTheWild/Saved/SaveGames/slot.sav");
    fs::create_dir_all(save.parent().unwrap())?;
    fs::write(&save, b"preserve")?;
    let (sk, pk) = generate_key();
    let original = seal(&sk, &first)?;
    let proof = seal(&sk, &next)?;
    let digest = catalog::digest(&proof)?;
    let package = Package {
        version: first.version.clone(),
        source: "https://example.invalid".into(),
        channel: first.channel.clone(),
        public_key: pk,
        sha256: catalog::digest(&original)?,
        size: first.total_size(),
        exe: first.exe.clone(),
        track_channel: true,
        requires_key: true,
    };
    let sealed = resume::seal("fotw", &digest, &library, Some(&old), &new)?;
    app.store.change(|s| {
        let slot = s.edit("fotw");
        slot.active = Some(Binding {
            root: old.clone(),
            version: first.version.clone(),
            proof: Some(original),
            anchor: None,
            recovered: None,
        });
        slot.pending = Some(digest.clone());
        slot.prepared = Some(sealed);
        slot.available = Some(proof);
    })?;
    if connected {
        saves::connect(&old, &new, "fotw", None)?;
    }
    drop(app);
    if damaged {
        fs::write(new.join("FallenOfTheWild/Content/Data.pak"), b"broken")?;
    }
    let mut restarted = Studio::new(profile, tmp.path().to_owned())?;
    restarted.games[0].package = Some(package);
    let g = &restarted.games[0];
    assert!(restarted.store.get().slot(g).key.is_none());
    let mut updates = Vec::new();
    let outcome = restarted
        .perform(
            "fotw",
            Action::Transfer { digest },
            |p| updates.push(p.clone()),
            |_, _| unreachable!(),
        )
        .await;
    let state = restarted.store.get().slot(g);
    assert!(state.prepared.is_none());
    if damaged {
        let message = outcome.unwrap_err().to_string();
        assert!(message.contains("Контрольная сумма"));
        assert_eq!(state.active.unwrap().root, old);
        assert!(state.pending.is_some());
    } else {
        outcome?;
        assert!(state.pending.is_none());
        assert_eq!(state.previous.unwrap().root, old);
        let current = state.active.unwrap();
        assert_eq!(current.root, new);
        let expected = old.join("FallenOfTheWild/Saved").canonicalize()?;
        assert_eq!(current.check_anchor("fotw").await?, Some(expected));
        assert_eq!(updates.last().unwrap().file, "Завершение установки");
        assert_eq!(updates.last().unwrap().done, next.total_size());
        restarted
            .perform("fotw", Action::Rollback, |_| {}, |_, _| unreachable!())
            .await?;
        assert_eq!(restarted.store.get().slot(g).active.unwrap().root, old);
    }
    assert_eq!(fs::read(&save)?, b"preserve");
    let old_data = fs::read(old.join("FallenOfTheWild/Content/Data.pak"))?;
    assert_eq!(old_data, b"before");
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn prepared_build_reopens_offline_and_can_be_rolled_back() -> Result<()> {
    after_restart(false, false).await
}

#[cfg(windows)]
#[tokio::test]
async fn failed_final_settings_write_reuses_the_existing_save_link() -> Result<()> {
    after_restart(false, true).await
}

#[cfg(windows)]
#[tokio::test]
async fn same_size_corruption_after_rename_preserves_the_active_build() -> Result<()> {
    after_restart(true, false).await
}

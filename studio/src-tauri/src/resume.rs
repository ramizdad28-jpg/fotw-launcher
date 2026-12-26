//! Record the destination *before* moving a verified tree out of staging.
//! The record is not a trust root. A resumed build must still pass all
//! signature, path, hash and save-target checks before it can become active.
use crate::vault;
use anyhow::{anyhow, ensure, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const RECORD: &str = "Не удалось записать путь для продолжения установки. Проверьте настройки RAMVERIC Launcher и место на диске.";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepared {
    game: String,
    digest: String,
    library: PathBuf,
    source: Option<PathBuf>,
    slot: String,
}

fn valid_slot(slot: &str) -> bool {
    slot.strip_prefix("build-").is_some_and(|suffix| {
        (1..=64).contains(&suffix.len()) && suffix.bytes().all(|c| c.is_ascii_alphanumeric())
    })
}

pub fn seal(
    id: &str,
    digest: &str,
    library: &Path,
    old: Option<&Path>,
    destination: &Path,
) -> Result<String> {
    let dir = destination.parent().ok_or_else(|| anyhow!(RECORD))?;
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!(RECORD))?;
    ensure!(
        valid_slot(name)
            && destination
                == library
                    .join("RAMVERIC Games")
                    .join(id)
                    .join(name)
                    .join("game")
            && old != Some(destination),
        RECORD
    );
    let entry = Prepared {
        game: id.to_owned(),
        digest: digest.to_owned(),
        library: library.to_owned(),
        source: old.map(Path::to_owned),
        slot: name.to_owned(),
    };
    vault::seal(&serde_json::to_string(&entry)?).map_err(|_| anyhow!(RECORD))
}

pub fn destination(
    sealed: Option<&str>,
    id: &str,
    digest: &str,
    library: &Path,
    old: Option<&Path>,
) -> Option<PathBuf> {
    let plain = vault::open(sealed?).ok()?;
    let entry: Prepared = serde_json::from_str(&plain).ok()?;
    if entry.game != id
        || entry.digest != digest
        || entry.library != library
        || entry.source.as_deref() != old
        || !valid_slot(&entry.slot)
    {
        return None;
    }
    Some(
        library
            .join("RAMVERIC Games")
            .join(id)
            .join(entry.slot)
            .join("game"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_pending_destination_can_be_reopened() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let old = base.join("old");
        let target = base.join("RAMVERIC Games/fotw/build-A68pf7/game");
        let sealed = seal("fotw", "hash", base, Some(&old), &target).unwrap();
        let lookup = |id: &str, digest: &str, library: &Path, prev: Option<&Path>| {
            destination(Some(&sealed), id, digest, library, prev)
        };
        assert_eq!(
            lookup("fotw", "hash", base, Some(&old)),
            Some(target.clone())
        );
        assert!(lookup("fotw", "new", base, Some(&old)).is_none());
        assert!(lookup("other", "hash", base, Some(&old)).is_none());
        assert!(lookup("fotw", "hash", base, None).is_none());
        assert!(lookup("fotw", "hash", &old, Some(&old)).is_none());
        assert!(seal("fotw", "hash", base, None, &old).is_err());
        assert!(seal("fotw", "hash", base, Some(&target), &target).is_err());
        assert!(destination(Some("edited"), "fotw", "hash", base, Some(&old)).is_none());
        assert!(!valid_slot("build-../other") && !valid_slot("build-.."));
    }
}

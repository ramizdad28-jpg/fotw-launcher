//! The preview never writes the legacy settings file or an imported game.
//! Persist one transaction (binding, rollback point, metadata, pending download)
//! and only then replace the in-memory state.
use crate::{
    catalog::{Game, Package},
    saves, vault,
};
use anyhow::{anyhow, ensure, Result};
use fotw_core::{Envelope, Manifest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const WRITE:&str="Не удалось сохранить настройки RAMVERIC Launcher. Проверьте место на диске и права на папку. Прежняя установка сохранена.";
const DATA:&str="Не удалось прочитать настройки RAMVERIC Launcher. Исходный файл сохранён. Проверьте права и содержимое settings.json.";
const WRONG_ANCHOR: &str =
    "Не удалось подтвердить исходную папку сохранений. Вернитесь к предыдущей установке.";
const MAX_SETTINGS: u64 = 32 * 1024 * 1024;
const MAX_LOG: u64 = 256 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Binding {
    pub root: PathBuf,
    pub version: String,
    pub proof: Option<Envelope>,
    #[serde(default)]
    pub recovered: Option<fotw_core::Installed>,
    // DPAPI protects the binding of the exact old directory to this new root.
    pub anchor: Option<String>,
}

impl Binding {
    pub fn trusted(&self, p: &Package) -> Result<Option<Manifest>> {
        ensure!(self.proof.is_none() || self.recovered.is_none(), DATA);
        self.proof.as_ref().map(|e| p.trusted(e)).transpose()
    }
    pub fn bind_saves(&mut self, id: &str, path: Option<PathBuf>) -> Result<()> {
        self.anchor = if let Some(anchor) = path {
            let identity = saves::identity(&anchor)?;
            let value = serde_json::to_string(&(id, &self.root, anchor, identity))?;
            Some(vault::seal(&value).map_err(|_| anyhow!(WRONG_ANCHOR))?)
        } else {
            None
        };
        Ok(())
    }
    fn check_saves(&self, id: &str) -> Result<Option<PathBuf>> {
        let anchor = if let Some(ref sealed) = self.anchor {
            let plain = vault::open(sealed).map_err(|_| anyhow!(WRONG_ANCHOR))?;
            let (game, root, path, identity): (String, PathBuf, PathBuf, String) =
                serde_json::from_str(&plain).map_err(|_| anyhow!(WRONG_ANCHOR))?;
            ensure!(
                id == game && self.root == root && saves::identity(&path)? == identity,
                WRONG_ANCHOR
            );
            Some(path)
        } else {
            None
        };
        saves::verify(&self.root, id, anchor.as_deref())?;
        Ok(anchor)
    }
    pub async fn check_anchor(&self, id: &str) -> Result<Option<PathBuf>> {
        let active = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || active.check_saves(&id))
            .await
            .map_err(|_| anyhow!(WRONG_ANCHOR))?
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Slot {
    pub active: Option<Binding>,
    pub previous: Option<Binding>,
    pub available: Option<Envelope>,
    pub key: Option<String>,
    pub pending: Option<String>,
    /// Windows-sealed locator for a transfer interrupted just before activation.
    pub prepared: Option<String>,
}
impl Slot {
    pub fn activate(&mut self, b: Binding) {
        if self.active.as_ref().is_some_and(|a| a.root != b.root) {
            self.previous = self.active.take();
        }
        self.active = Some(b);
        self.pending = None;
        self.prepared = None;
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub library: PathBuf,
    pub theme: String,
    pub direct: bool,
    pub games: BTreeMap<String, Slot>,
}

impl Settings {
    pub fn slot(&self, game: &Game) -> Slot {
        self.games.get(&game.id).cloned().unwrap_or_default()
    }
    pub fn edit(&mut self, id: &str) -> &mut Slot {
        self.games.entry(id.to_owned()).or_default()
    }
}

pub struct Store {
    path: PathBuf,
    data: Mutex<Settings>,
    log: Mutex<()>,
    read_only: bool,
}
fn read_settings(path: &Path) -> Result<Settings> {
    let file = fs::File::open(path)?;
    ensure!(file.metadata()?.len() <= MAX_SETTINGS, DATA);
    let s: Settings = serde_json::from_reader(file.take(MAX_SETTINGS))?;
    ensure!(
        matches!(s.theme.as_str(), "dark" | "light") && s.library.is_absolute(),
        DATA
    );
    ensure!(
        s.games
            .values()
            .all(|slot| slot.key.as_ref().is_none_or(|k| k.starts_with("dpapi:v1:"))),
        DATA
    );
    Ok(s)
}
fn save(path: &Path, s: &Settings) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!(WRITE))?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, s)?;
    tmp.flush()?;
    ensure!(tmp.as_file().metadata()?.len() <= MAX_SETTINGS, WRITE);
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
impl Store {
    pub fn open(dir: PathBuf, library: PathBuf) -> Self {
        let path = dir.join("settings.json");
        let (settings, read_only) = match path.try_exists() {
            Ok(false) => (None, false),
            Ok(true) => match read_settings(&path) {
                Ok(v) => (Some(v), false),
                Err(_) => (None, true),
            },
            Err(_) => (None, true),
        };
        let s = settings.unwrap_or(Settings {
            library,
            theme: "dark".into(),
            direct: false,
            games: Default::default(),
        });
        Self {
            path,
            data: Mutex::new(s),
            log: Mutex::new(()),
            read_only,
        }
    }
    pub fn warning(&self) -> Option<&'static str> {
        self.read_only.then_some(DATA)
    }
    pub fn get(&self) -> Settings {
        self.data.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn change(&self, f: impl FnOnce(&mut Settings)) -> Result<()> {
        ensure!(!self.read_only, DATA);
        let mut current = self.data.lock().map_err(|_| anyhow!(WRITE))?;
        let mut next = current.clone();
        f(&mut next);
        save(&self.path, &next).map_err(|_| anyhow!(WRITE))?;
        *current = next;
        Ok(())
    }
    fn log_file(&self) -> PathBuf {
        self.path.with_file_name("errors.log")
    }

    // Log only a screened, user-facing message. No API responses, raw exceptions,
    // paths, URLs, credentials or application arguments.
    pub fn record(&self, area: &str, reason: &str) {
        let _guard = self.log.lock().unwrap_or_else(|e| e.into_inner());
        let Some(dir) = self.path.parent() else {
            return;
        };
        if fs::create_dir_all(dir).is_err() {
            return;
        }
        let p = self.log_file();
        let clean = if reason.len() > 2048
            || ["://", "dpapi:", "Bearer ", "\\", "?X-Amz-", "\n", "\r"]
                .iter()
                .any(|token| reason.contains(token))
        {
            "Операция не выполнена. Подробности скрыты."
        } else {
            reason
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Ok(m) = fs::symlink_metadata(&p) {
            if !m.is_file() || m.is_symlink() {
                return;
            }
            if m.len() > MAX_LOG {
                let mut tmp = match tempfile::NamedTempFile::new_in(dir) {
                    Ok(t) => t,
                    Err(_) => return,
                };
                let _ = writeln!(tmp, "{stamp}\tЖурнал\tНачат новый журнал RAMVERIC Launcher.");
                if tmp.persist(&p).is_err() {
                    return;
                }
            }
        }
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{stamp}\t{area}\t{clean}");
        }
    }
    pub fn errors(&self) -> String {
        let _guard = self.log.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = String::new();
        if let Ok(f) = fs::File::open(self.log_file()) {
            let _ = f.take(MAX_LOG + 4096).read_to_string(&mut s);
        }
        s.lines().rev().take(80).collect::<Vec<_>>().join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_profile_ignores_other_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("unrelated-application");
        fs::create_dir(&dir).unwrap();
        let p = dir.join("settings.json");
        let root = tmp.path().join("Игра");
        let b = serde_json::to_vec(
            &serde_json::json!({"install_dir":root,"key":"fixture-only","reports_opt_in_v2":true}),
        )
        .unwrap();
        fs::write(&p, &b).unwrap();
        let fresh = Store::open(tmp.path().join("preview"), tmp.path().to_owned());
        fresh.change(|s| s.theme = "light".to_owned()).unwrap();
        assert!(!fs::read_to_string(&fresh.path)
            .unwrap()
            .contains("fixture-only"));
        assert_eq!(fs::read(&p).unwrap(), b);
        assert!(fresh.get().games.is_empty());
    }
    #[test]
    fn failed_write_cannot_switch_the_active_version() {
        let tmp = tempfile::tempdir().unwrap();
        let app = Store::open(tmp.path().to_owned(), tmp.path().to_owned());
        let binding = |v: &str| Binding {
            root: tmp.path().join(v),
            version: v.to_owned(),
            proof: None,
            recovered: None,
            anchor: None,
        };
        app.change(|s| s.edit("fotw").activate(binding("old")))
            .unwrap();
        fs::rename(&app.path, tmp.path().join("protected")).unwrap();
        fs::create_dir(&app.path).unwrap();
        assert!(app
            .change(|s| s.edit("fotw").activate(binding("new")))
            .is_err());
        assert_eq!(
            app.get().games["fotw"].active.as_ref().unwrap().version,
            "old"
        );
    }
    #[test]
    fn corrupt_state_is_left_intact_and_log_redacts_urls() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("settings.json");
        fs::write(&p, "not-json").unwrap();
        let app = Store::open(tmp.path().to_owned(), tmp.path().to_owned());
        assert!(app.change(|_| {}).is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), "not-json");
        app.record("Сеть", "https://example.invalid/?access=demo");
        assert!(!app.errors().contains("demo"));
    }
}

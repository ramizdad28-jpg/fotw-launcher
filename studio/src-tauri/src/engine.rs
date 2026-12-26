use crate::{
    catalog::{self, Game},
    download, install, recover, resume, saves,
    storage::{Binding, Settings, Slot, Store},
    vault,
};
use anyhow::{anyhow, bail, ensure, Result};
use fotw_core::{Client, Envelope, Progress};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

const KEY:&str="Нужен ключ доступа к игре. Укажите его для загрузки. Установленная игра запускается без ключа.";
const OFFLINE:&str="Сервер загрузки недоступен. Проверьте подключение к интернету и повторите попытку. Установленная игра доступна без сети.";
const BAD: &str = "Не удалось подтвердить подпись или целостность пакета. Загрузка остановлена.";
const CORRUPT: &str = "Не удалось открыть ключ этого пользователя Windows. Введите его заново.";
const BUSY: &str = "Дождитесь завершения операции или приостановите загрузку.";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Link { path: PathBuf },
    Validate,
    Deep,
    Play,
    Rollback,
    Check { key: Option<String> },
    Transfer { digest: String },
    ForgetKey,
    Unlink,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Preference {
    Library { path: PathBuf },
    Theme { value: String },
    Direct { value: bool },
}

pub struct Studio {
    pub store: Store,
    games: Vec<Game>,
    gate: tokio::sync::Mutex<()>,
    stop: Arc<AtomicBool>,
    running: Arc<Mutex<BTreeSet<String>>>,
}

fn network_error(e: anyhow::Error) -> anyhow::Error {
    let msg = e.to_string();
    if msg.starts_with("KEY:") {
        anyhow!("Сервер отклонил ключ доступа. Проверьте его и повторите попытку.")
    } else if msg.contains("подпис")
        || msg.contains("манифест")
        || msg.contains("канал")
        || msg.contains("читается")
    {
        anyhow!(BAD)
    } else if msg.contains("на сервере нет") {
        anyhow!("Сервер не нашёл пакет этой игры. Повторите проверку позже.")
    } else {
        anyhow!(OFFLINE)
    }
}

fn access(game: &Game, slot: &Slot, key: Option<&str>, direct: bool) -> Result<Client> {
    let p = game.package()?;
    let token = if let Some(value) = key {
        value.trim().to_owned()
    } else if let Some(saved) = &slot.key {
        vault::open(saved).map_err(|_| anyhow!(CORRUPT))?
    } else {
        String::new()
    };
    ensure!(!p.requires_key || !token.is_empty(), KEY);
    ensure!(
        token.len() <= 4096 && token.bytes().all(|c| c.is_ascii_graphic()),
        "Проверьте символы в ключе доступа."
    );
    let mut client = Client::new(&p.source, &token).map_err(|_| anyhow!(OFFLINE))?;
    client.direct = direct && game.id == "fotw";
    Ok(client)
}

async fn signed(client: &Client, game: &Game, slot: &Slot) -> Result<Envelope> {
    let p = game.package()?;
    let (_, envelope) = tokio::time::timeout(
        Duration::from_secs(22),
        client.signed_manifest(&p.channel, &p.public_key),
    )
    .await
    .map_err(|_| anyhow!(OFFLINE))?
    .map_err(network_error)?;
    p.trusted(&envelope)?;
    if let Some(e) = &slot.available {
        catalog::monotonic(e, &envelope, p)?
    }
    if let Some(e) = slot.active.as_ref().and_then(|b| b.proof.as_ref()) {
        catalog::monotonic(e, &envelope, p)?
    }
    Ok(envelope)
}

fn pack_view(game: &Game, s: &Settings) -> Value {
    let mut out = json!({
        "id":game.id,"title":game.title,"tag":game.tag,"description":game.description,
        "media":game.media,"caption":game.caption,"news":game.news,
        "ready":false
    });
    let Some(ref p) = game.package else {
        return out;
    };
    let slot = s.slot(game);
    out["ready"] = true.into();
    out["installed"] = json!(slot.active.as_ref().map(|b| (&b.root, &b.version)));
    out["previous"] = json!(slot.previous.as_ref().map(|b| (&b.root, &b.version)));
    out["version"] = json!(p.version);
    out["size"] = json!(p.size);
    out["channel"] = json!(p.channel);
    out["exe"] = json!(p.exe);
    out["key_required"] = p.requires_key.into();
    out["has_key"] = slot.key.is_some().into();
    out["pending"] = json!(slot.pending);
    out["prepared"] = slot.prepared.is_some().into();
    if let Some(e) = slot.available.as_ref() {
        if let Ok(m) = p.trusted(e) {
            out["version"] = json!(m.version);
            out["size"] = json!(m.total_size());
            out["news"] = json!(m.news);
            out["digest"] = json!(catalog::digest(e).ok());
        }
    }
    out
}

fn valid_library(p: &Path) -> bool {
    #[cfg(windows)]
    if !matches!(p.components().next(),Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(),std::path::Prefix::Disk(_)))
    {
        return false;
    }
    p.is_absolute()
        && !p
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && p.is_dir()
}

impl Studio {
    pub fn new(dir: PathBuf, local: PathBuf) -> Result<Self> {
        let store = Store::open(dir, local.join("RAMVERIC"));
        Ok(Self {
            store,
            games: catalog::load()?,
            gate: Default::default(),
            stop: Default::default(),
            running: Default::default(),
        })
    }
    pub fn view(&self) -> Value {
        let s = self.store.get();
        let running = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        json!({
            "games":self.games.iter().map(|game|pack_view(game,&s)).collect::<Vec<_>>(),
            "library":s.library,"theme":s.theme,"direct":s.direct,
            "warning":self.store.warning(),"running":running,
            "build":env!("CARGO_PKG_VERSION")
        })
    }
    pub fn preference(&self, choice: Preference) -> Result<()> {
        match choice {
            Preference::Theme { value } => {
                ensure!(
                    matches!(value.as_str(), "dark" | "light"),
                    "Выберите светлую или тёмную тему."
                );
                self.store.change(|s| s.theme = value)
            }
            Preference::Library { path } => {
                let _guard = self.gate.try_lock().map_err(|_| anyhow!(BUSY))?;
                ensure!(
                    valid_library(&path),
                    "Выберите существующую папку на локальном диске."
                );
                self.store.change(|s| s.library = path)
            }
            Preference::Direct { value } => self.store.change(|s| s.direct = value),
        }
    }
    pub async fn update_launcher(&self, version: &str) -> std::result::Result<(), String> {
        let _guard = self.gate.try_lock().map_err(|_| BUSY.to_owned())?;
        if !self.running.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            return Err("Закройте игру перед обновлением лаунчера.".into());
        }
        crate::updater::install(version).await
    }

    pub fn pause(&self) {
        self.stop.store(true, Ordering::Release)
    }

    async fn cancellable<T>(
        &self,
        work: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        self.stop.store(false, Ordering::Release);
        let cancelled = async {
            while !self.stop.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => bail!("Проверка отменена."),
            result = work => {
                ensure!(!self.stop.load(Ordering::Acquire), "Проверка отменена.");
                result
            }
        }
    }

    pub async fn perform(
        &self,
        id: &str,
        action: Action,
        mut progress: impl FnMut(&Progress) + Send,
        exited: impl FnOnce(String, i32) + Send + 'static,
    ) -> Result<Value> {
        let _guard = self.gate.try_lock().map_err(|_| anyhow!(BUSY))?;
        let game = self
            .games
            .iter()
            .find(|g| g.id == id)
            .ok_or_else(|| anyhow!("Игры нет в каталоге."))?;
        let p = game.package()?;
        let settings = self.store.get();
        let slot = settings.slot(game);
        let active = || {
            slot.active
                .as_ref()
                .ok_or_else(|| anyhow!("Игра не установлена. Выберите папку или установите игру."))
        };
        if self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
            && !matches!(
                &action,
                Action::Check { .. } | Action::Validate | Action::ForgetKey
            )
        {
            bail!("Игра запущена. Закройте её перед этой операцией.");
        }
        match action {
            Action::Link { path } => {
                let known = slot
                    .active
                    .iter()
                    .chain(slot.previous.iter())
                    .find(|b| b.root == path);
                let binding = self
                    .cancellable(async {
                        Ok(match known {
                            Some(b) if b.anchor.is_some() => {
                                // Never silently forget a verified link to Saved.
                                verify_binding(game, b, true, &mut progress).await?;
                                b.clone()
                            }
                            _ => inspect_folder(game, &slot, path, &mut progress).await?,
                        })
                    })
                    .await?;
                self.store.change(|s| s.edit(id).activate(binding))?;
            }
            Action::Validate => {
                verify_binding(game, active()?, false, &mut progress).await?;
            }
            Action::Deep => {
                self.cancellable(verify_binding(game, active()?, true, &mut progress))
                    .await?;
            }
            Action::Play => {
                let current = active()?;
                let trusted = current.trusted(p)?;
                // Cancelling after CreateProcess must never lose the owned child handle.
                self.stop.store(false, Ordering::Release);
                let mut child = tokio::select! {
                    biased;
                    _ = async {
                        while !self.stop.load(Ordering::Acquire) {
                            tokio::time::sleep(Duration::from_millis(75)).await;
                        }
                    } => bail!("Проверка отменена."),
                    launched = async {
                        current.check_anchor(id).await?;
                        if let Some(index) = &current.recovered {
                            install::launch_recovered_progress(&current.root, id, index, &mut progress).await
                        } else {
                            install::launch_progress(&current.root, id, trusted.as_ref(), &mut progress).await
                        }
                    } => launched?,
                };
                let id = id.to_owned();
                let running = self.running.clone();
                running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id.clone());
                std::thread::spawn(move || {
                    let code = child
                        .wait()
                        .ok()
                        .and_then(|status| status.code())
                        .unwrap_or(-1);
                    running
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id);
                    exited(id, code);
                });
            }
            Action::Rollback => {
                let prior = slot
                    .previous
                    .ok_or_else(|| anyhow!("Нет предыдущей установки."))?;
                self.cancellable(verify_binding(game, &prior, true, &mut progress))
                    .await?;
                self.store.change(|s| s.edit(id).activate(prior))?;
            }
            Action::Check { key } => {
                let clean = key.as_deref().map(str::trim).filter(|v| !v.is_empty());
                let client = access(game, &slot, clean, settings.direct)?;
                let verified = self.cancellable(signed(&client, game, &slot)).await?;
                let digest = catalog::digest(&verified)?;
                let saved = clean
                    .map(vault::seal)
                    .transpose()
                    .map_err(|_| anyhow!(CORRUPT))?;
                self.store.change(|s| {
                    let target = s.edit(id);
                    if let Some(sealed) = saved {
                        target.key = Some(sealed)
                    }
                    if target.pending.as_ref() != Some(&digest) {
                        target.pending = None;
                        target.prepared = None;
                    }
                    target.available = Some(verified);
                })?;
            }
            Action::Unlink => {
                active()?;
                self.store.change(|s| {
                    let target = s.edit(id);
                    target.previous = target.active.take();
                    target.pending = None;
                    target.prepared = None;
                })?;
            }
            Action::ForgetKey => {
                self.store.change(|s| s.edit(id).key = None)?;
            }
            Action::Transfer { digest } => {
                self.stop.store(false, Ordering::Release);
                let proof = slot
                    .available
                    .as_ref()
                    .ok_or_else(|| anyhow!("Сначала проверьте доступную версию."))?;
                let m = p.trusted(proof)?;
                ensure!(
                    catalog::digest(proof)? == digest,
                    "Версия изменилась. Подтвердите её повторно."
                );
                if let Some(active) = slot.active.as_ref() {
                    if let Some(prev) = active.proof.as_ref() {
                        catalog::monotonic(prev, proof, p)?
                    }
                }
                let existing = slot.active.as_ref().map(|old| old.root.as_path());
                let old_anchor = match &slot.active {
                    Some(old) => old.check_anchor(id).await?,
                    None => None,
                };
                let planned = resume::destination(
                    slot.prepared.as_deref(),
                    id,
                    &digest,
                    &settings.library,
                    existing,
                );
                let prepared = match planned {
                    Some(path)
                        if path.try_exists().map_err(|_| {
                            anyhow!("Подключите диск с загруженной версией и повторите попытку.")
                        })? =>
                    {
                        Some(path)
                    }
                    _ => None,
                };
                let root = if let Some(path) = prepared {
                    // A final settings write may have failed, or Windows closed
                    // after the rename. Never trust a prepared tree by name.
                    if self.stop.load(Ordering::Acquire) {
                        return Ok(json!({"paused":true,"view":self.view()}));
                    }
                    let verified = self
                        .cancellable(install::verify_progress(
                            &path,
                            id,
                            Some(&m),
                            true,
                            &mut progress,
                        ))
                        .await;
                    if let Err(e) = verified {
                        if self.stop.load(Ordering::Acquire) {
                            return Ok(json!({"paused":true,"view":self.view()}));
                        }
                        self.store.change(|s| s.edit(id).prepared = None)?;
                        bail!("{e} Повторите загрузку для новой проверки. Активная установка не изменена.");
                    }
                    path
                } else {
                    let client = access(game, &slot, None, settings.direct)?;
                    self.store.change(|s| {
                        let target = s.edit(id);
                        target.pending = Some(digest.clone());
                        target.prepared = None;
                    })?;
                    let destination = download::stage_with_target(
                        &settings.library,
                        id,
                        existing,
                        &client,
                        &m,
                        self.stop.clone(),
                        &mut progress,
                        |target| {
                            let sealed =
                                resume::seal(id, &digest, &settings.library, existing, target)?;
                            self.store.change(|s| s.edit(id).prepared = Some(sealed))
                        },
                    )
                    .await?;
                    let Some(root) = destination else {
                        return Ok(json!({"paused":true,"view":self.view()}));
                    };
                    root
                };
                if self.stop.load(Ordering::Acquire) {
                    return Ok(json!({"paused":true,"view":self.view()}));
                }
                progress(&Progress {
                    file: "Завершение установки".to_owned(),
                    done: m.total_size(),
                    total: m.total_size(),
                    ..Default::default()
                });
                install::verify(&root, id, Some(&m), false).await?;
                let mut candidate = Binding {
                    root,
                    version: m.version,
                    proof: Some(proof.clone()),
                    recovered: None,
                    anchor: None,
                };
                if let Some(original) = &slot.active {
                    original.check_anchor(id).await?;
                    let old = original.root.clone();
                    let name = id.to_owned();
                    candidate = tokio::task::spawn_blocking(move || -> Result<Binding> {
                        let anchor =
                            saves::connect(&old, &candidate.root, &name, old_anchor.as_deref())?;
                        candidate.bind_saves(&name, anchor)?;
                        Ok(candidate)
                    })
                    .await
                    .map_err(|_| {
                        anyhow!("Не удалось проверить сохранения. Активна старая версия.")
                    })??;
                }
                if let Some(original) = &slot.active {
                    original.check_anchor(id).await?;
                }
                candidate.check_anchor(id).await?;
                self.store.change(|s| s.edit(id).activate(candidate))?;
            }
        }
        Ok(json!({"view":self.view()}))
    }
}

async fn inspect_folder(
    game: &Game,
    slot: &Slot,
    path: PathBuf,
    progress: &mut (impl FnMut(&Progress) + Send),
) -> Result<Binding> {
    let id = game.id.as_str();
    let p = game.package()?;
    // Reading the signed release's known file set is sufficient to recover a
    // missing 0.0.7 index. Never write into a manually selected installation.
    let unindexed = if id == "fotw" {
        let root = path.clone();
        tokio::task::spawn_blocking(move || recover::needed(&root))
            .await
            .map_err(|_| anyhow!(BAD))??
    } else {
        false
    };
    let local = if unindexed {
        match recover::index_progress(&path, progress).await {
            Ok(index) => install::verify_recovered(&path, id, &index, false)
                .await
                .map(|i| (i, Some(index))),
            Err(e) => Err(e),
        }
    } else {
        install::verify_progress(&path, id, None, true, progress)
            .await
            .map(|index| (index, None))
    };
    let (index, recovered, proof) = match local {
        Ok((i, recovered)) => (i, recovered, None),
        Err(error) => {
            // A different version can only be verified with a matching,
            // signature-checked manifest from this game's own channel.
            let proof = slot.available.as_ref().or_else(|| {
                slot.active
                    .iter()
                    .chain(slot.previous.iter())
                    .find(|b| b.root == path)?
                    .proof
                    .as_ref()
            });
            let Some(proof) = proof else {
                return Err(error);
            };
            let m = p.trusted(proof)?;
            (
                install::verify_progress(&path, id, Some(&m), true, progress).await?,
                None,
                Some(proof.clone()),
            )
        }
    };
    let b = Binding {
        root: path,
        version: index.version.ok_or_else(|| anyhow!(BAD))?,
        proof,
        recovered,
        anchor: None,
    };
    b.check_anchor(id).await?;
    Ok(b)
}

async fn verify_binding(
    game: &Game,
    b: &Binding,
    deep: bool,
    progress: &mut (impl FnMut(&Progress) + Send),
) -> Result<()> {
    let trusted = b.trusted(game.package()?)?;
    let inst = if let Some(index) = &b.recovered {
        install::verify_recovered_progress(&b.root, &game.id, index, deep, progress).await?
    } else {
        install::verify_progress(&b.root, &game.id, trusted.as_ref(), deep, progress).await?
    };
    ensure!(inst.version.as_ref() == Some(&b.version), BAD);
    b.check_anchor(&game.id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn offline_check_does_not_change_the_active_installation() {
        let tmp = tempfile::tempdir().unwrap();
        let app = Studio::new(tmp.path().join("preview"), tmp.path().into()).unwrap();
        let game = &app.games[0];
        let mut slot = Slot::default();
        slot.active = Some(Binding {
            root: tmp.path().join("old"),
            version: "test".into(),
            proof: None,
            recovered: None,
            anchor: None,
        });
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(&format!("http://{}", server.local_addr().unwrap()), "").unwrap();
        drop(server);
        assert_eq!(
            signed(&client, game, &slot)
                .await
                .err()
                .unwrap()
                .to_string(),
            OFFLINE
        );
        assert!(slot.active.unwrap().root.ends_with("old"));
    }
    #[tokio::test]
    async fn unconfigured_game_refuses_even_direct_ipc_and_missing_keys_do_not_go_online() {
        let t = tempfile::tempdir().unwrap();
        let app = Studio::new(t.path().join("preview"), t.path().into()).unwrap();
        for id in ["backrooms", "civifront", "wings", "../other"] {
            assert!(app
                .perform(
                    id,
                    Action::Transfer {
                        digest: String::new()
                    },
                    |_| {},
                    |_, _| {}
                )
                .await
                .is_err());
        }
        assert_eq!(
            app.perform("fotw", Action::Check { key: None }, |_| {}, |_, _| {})
                .await
                .unwrap_err()
                .to_string(),
            KEY
        );
        assert!(!app.store.get().games.contains_key("fotw"));
    }
}

#[cfg(test)]
#[path = "activation_tests.rs"]
mod activation_tests;

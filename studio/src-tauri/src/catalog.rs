//! The WebView can name a game. It cannot provide URLs, program names,
//! arguments, public keys, version numbers or file hashes.
use anyhow::{anyhow, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use fotw_core::{Envelope, Manifest, NewsItem};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Game {
    pub id: String,
    pub title: String,
    pub tag: String,
    pub description: String,
    pub media: Vec<String>,
    pub caption: String,
    pub news: Vec<NewsItem>,
    pub package: Option<Package>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub version: String,
    pub source: String,
    pub channel: String,
    pub public_key: String,
    pub sha256: String,
    pub size: u64,
    pub exe: String,
    #[serde(default)]
    pub track_channel: bool,
    #[serde(default)]
    pub requires_key: bool,
}

const BAD: &str = "Неверные данные каталога. Загрузите проверенную копию RAMVERIC Launcher.";
const WRONG: &str = "Пакет не соответствует выбранной игре или версии. Установка остановлена.";

fn simple(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn version(s: &str) -> Result<[u32; 3]> {
    let mut parts = s.split('.');
    let mut out = [0; 3];
    for n in &mut out {
        let part = parts.next().ok_or_else(|| anyhow!(WRONG))?;
        *n = part.parse::<u32>().map_err(|_| anyhow!(WRONG))?;
        ensure!(n.to_string() == part, WRONG);
    }
    ensure!(parts.next().is_none(), WRONG);
    Ok(out)
}

pub fn load() -> Result<Vec<Game>> {
    let games: Vec<Game> = serde_json::from_str(include_str!("../../catalog.json"))?;
    let mut ids = BTreeSet::new();
    let mut channels = BTreeSet::new();
    for g in &games {
        ensure!(
            simple(&g.id) && ids.insert(g.id.clone()) && !g.title.trim().is_empty(),
            BAD
        );
        ensure!(
            !g.media.is_empty() && g.media.iter().all(|s| simple(s)),
            BAD
        );
        if let Some(p) = &g.package {
            let url = reqwest::Url::parse(&p.source)?;
            ensure!(
                url.scheme() == "https"
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.path() == "/"
                    && url.port().is_none(),
                BAD
            );
            ensure!(
                simple(&p.channel)
                    && p.size > 0
                    && p.sha256.len() == 64
                    && p.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                    && STANDARD.decode(&p.public_key)?.len() == 32,
                BAD
            );
            ensure!(
                channels.insert((p.public_key.trim().to_owned(), p.channel.clone())),
                BAD
            );
            fotw_core::check_rel_path(&p.exe)?;
            ensure!(
                !fotw_core::is_user_data(&p.exe) && p.exe.to_ascii_lowercase().ends_with(".exe"),
                BAD
            );
            version(&p.version)?;
            if g.id == "fotw" {
                ensure!(
                    p.source == include_str!("../../../launcher/src-tauri/server.txt").trim()
                        && p.public_key == fotw_core::ALPHA_NEXT.trim()
                        && p.channel == "alpha"
                        && p.exe == "FallenOfTheWild.exe"
                        && p.requires_key,
                    BAD
                );
            }
        }
    }
    Ok(games)
}

impl Game {
    pub fn package(&self) -> Result<&Package> {
        self.package
            .as_ref()
            .ok_or_else(|| anyhow!("Игра в разработке. Пакет пока недоступен."))
    }
}

pub fn digest(envelope: &Envelope) -> Result<String> {
    let bytes = STANDARD.decode(&envelope.m).map_err(|_| anyhow!(WRONG))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
impl Package {
    /// Called on network data and each time a locally cached manifest is used.
    /// No local index or cache can grant trust to a foreign package.
    pub fn trusted(&self, envelope: &Envelope) -> Result<Manifest> {
        let m = fotw_core::open_envelope(&self.public_key, envelope).map_err(|_| {
            anyhow!(
                "Не удалось подтвердить подпись или целостность манифеста. Обновление отменено."
            )
        })?;
        ensure!(m.channel == self.channel && m.exe == self.exe, WRONG);
        let total = m
            .files
            .iter()
            .try_fold(0u64, |sum, f| sum.checked_add(f.size))
            .ok_or_else(|| anyhow!(WRONG))?;
        ensure!(
            total > 0 && !m.files.iter().any(|f| fotw_core::is_user_data(&f.path)),
            WRONG
        );
        if m.version == self.version {
            ensure!(
                digest(envelope)? == self.sha256 && total == self.size,
                WRONG
            );
        } else {
            ensure!(
                self.track_channel && version(&m.version)? > version(&self.version)?,
                WRONG
            );
        }
        Ok(m)
    }
}

pub fn monotonic(previous: &Envelope, next: &Envelope, p: &Package) -> Result<()> {
    let old = p.trusted(previous)?;
    let new = p.trusted(next)?;
    ensure!(
        version(&new.version)? > version(&old.version)? || digest(previous)? == digest(next)?,
        "Сервер предложил более старую или изменённую версию. Установка отменена."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fotw_core::{generate_key, seal, FileEntry};
    fn sample() -> (String, Package, Manifest, Envelope) {
        let (sk, pk) = generate_key();
        let m = Manifest {
            channel: "test".into(),
            version: "1.2.3".into(),
            created: String::new(),
            exe: "Game.exe".into(),
            args: vec![],
            news: vec![],
            files: vec![FileEntry {
                path: "Game.exe".into(),
                sha256: "a".repeat(64),
                size: 5,
            }],
        };
        let e = seal(&sk, &m).unwrap();
        let p = Package {
            version: m.version.clone(),
            channel: m.channel.clone(),
            source: "https://example.invalid".into(),
            public_key: pk,
            sha256: digest(&e).unwrap(),
            size: 5,
            exe: m.exe.clone(),
            track_channel: true,
            requires_key: false,
        };
        (sk, p, m, e)
    }

    #[test]
    fn only_confirmed_games_can_be_installed() {
        let games = load().unwrap();
        assert_eq!(
            games.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(),
            ["fotw", "backrooms", "civifront", "wings"]
        );
        assert_eq!(games.iter().filter(|g| g.package().is_ok()).count(), 1);
        assert!(games[0].package().is_ok());
    }
    #[test]
    fn reject_other_channels_programs_rollbacks_and_same_version_substitution() {
        let (sk, mut p, mut m, e) = sample();
        p.trusted(&e).unwrap();
        m.version = "1.3.0".into();
        let next = seal(&sk, &m).unwrap();
        monotonic(&e, &next, &p).unwrap();
        assert!(monotonic(&next, &e, &p).is_err());
        p.track_channel = false;
        assert!(p.trusted(&next).is_err());
        p.track_channel = true;
        m.files[0].size = 9;
        let edited = seal(&sk, &m).unwrap();
        assert!(monotonic(&next, &edited, &p).is_err());
        m.channel = "other".into();
        assert!(p.trusted(&seal(&sk, &m).unwrap()).is_err());
        m.channel = "test".into();
        m.exe = "other.exe".into();
        m.files[0].path = m.exe.clone();
        assert!(p.trusted(&seal(&sk, &m).unwrap()).is_err());
        p.sha256 = "0".repeat(64);
        assert!(p.trusted(&e).is_err());
    }
    #[test]
    fn invalid_signature_or_size_cannot_grant_trust() {
        let (_, mut p, _, mut e) = sample();
        p.size = 6;
        assert!(p.trusted(&e).is_err());
        p.size = 5;
        e.sig.push('!');
        assert!(p.trusted(&e).is_err());
    }
}

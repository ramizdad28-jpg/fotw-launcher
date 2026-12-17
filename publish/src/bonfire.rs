//! Ключи голосового чата Bonfire. Хранятся рядом с ключами игры, но в своём файле
//! (_admin/bonfire-keys.json): только SHA-256, сами ключи сервер не знает.
//! Сервер Bonfire читает этот файл и пускает только по действующим ключам.

use crate::*;

pub const BONFIRE_KEYS_PATH: &str = "_admin/bonfire-keys.json";

#[derive(Serialize, Deserialize, Default)]
pub struct BfKeys {
    pub keys: BTreeMap<String, BfKey>,
}

#[derive(Serialize, Deserialize)]
pub struct BfKey {
    pub name: String,
    pub created: String,
    #[serde(default)]
    pub revoked: bool,
    /// Может создавать и удалять каналы и чужие сообщения.
    #[serde(default)]
    pub admin: bool,
}

pub async fn load(b: &Bucket) -> Result<BfKeys> {
    match b.get_object(BONFIRE_KEYS_PATH).await {
        Ok(r) if r.status_code() == 200 => Ok(serde_json::from_slice(r.bytes())?),
        _ => Ok(BfKeys::default()),
    }
}

async fn save(b: &Bucket, k: &BfKeys) -> Result<()> {
    let r = b
        .put_object_with_content_type(BONFIRE_KEYS_PATH, &serde_json::to_vec_pretty(k)?, "application/json")
        .await?;
    if r.status_code() != 200 {
        bail!("не удалось сохранить ключи Bonfire: {}", r.status_code());
    }
    Ok(())
}

pub async fn add(name: &str, admin: bool) -> Result<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 24 {
        bail!("имя от 1 до 24 символов");
    }
    let b = bucket(&load_config()?)?;
    let mut k = load(&b).await?;
    if k.keys.values().any(|v| v.name.to_lowercase() == name.to_lowercase() && !v.revoked) {
        bail!("у {name} уже есть действующий ключ Bonfire. Сначала отзови его.");
    }
    let mut raw = [0u8; 24];
    rand_core::OsRng.fill_bytes(&mut raw);
    let token = format!("bf-{}", hex::encode(raw));
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    k.keys.insert(hash, BfKey { name: name.into(), created: today(), revoked: false, admin });
    save(&b, &k).await?;
    println!("Ключ Bonfire для {name}{} (показывается один раз, передай лично):\n{token}", if admin { " (админ)" } else { "" });
    Ok(())
}

pub async fn revoke(name: &str) -> Result<()> {
    let b = bucket(&load_config()?)?;
    let mut k = load(&b).await?;
    let mut n = 0;
    for v in k.keys.values_mut().filter(|v| v.name.to_lowercase() == name.trim().to_lowercase() && !v.revoked) {
        v.revoked = true;
        n += 1;
    }
    if n == 0 {
        bail!("действующих ключей Bonfire у {name} нет");
    }
    save(&b, &k).await?;
    println!("Ключ Bonfire {name} отозван: чат отключит его в течение минуты.");
    Ok(())
}

pub async fn list() -> Result<()> {
    let b = bucket(&load_config()?)?;
    let k = load(&b).await?;
    if k.keys.is_empty() {
        println!("Ключей Bonfire пока нет.");
    }
    for v in k.keys.values() {
        println!(
            "{:<20} {}  {}{}",
            v.name,
            v.created,
            if v.revoked { "отозван" } else { "действует" },
            if v.admin { ", админ" } else { "" }
        );
    }
    Ok(())
}

use anyhow::{anyhow, Result};
#[cfg(windows)]
fn transform(data: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    use std::ptr::{null, null_mut};
    fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 }
    }
    if data.is_empty() || data.len() > 8192 { return Err("Invalid credential length".into()); }
    let input = blob(data);
    let entropy = blob("fotw-core".as_bytes());
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // Input buffers live through the synchronous call. Windows owns the output until LocalFree.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&input, null(), &entropy, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), &entropy, null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 || out.pbData.is_null() { return Err("Windows не удалось обработать ключ".into()); }
        let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(result)
    }
}

fn config_path() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow!("LOCALAPPDATA"))?;
    Ok(std::path::PathBuf::from(home).join("Ramveric/ReleaseKeys/publish-v1.dpapi"))
}

#[cfg(windows)]
pub fn configure(path: &str) -> Result<()> {
    use std::io::Write;
    let data = std::fs::read(path)?;
    let checked = parse(&data)?;
    if checked.access_key_id.is_empty() || checked.secret_access_key.is_empty() { anyhow::bail!("Пустые ключи R2"); }
    let cipher = transform(&data, true).map_err(|e| anyhow!(e))?;
    let file = config_path()?;
    std::fs::create_dir_all(file.parent().unwrap())?;
    // Do not silently overwrite a working configuration.
    let mut stream = std::fs::OpenOptions::new().create_new(true).write(true).open(file)?;
    stream.write_all(&cipher)?;
    stream.sync_all()?;
    Ok(())
}

#[cfg(not(windows))]
pub fn configure(_: &str) -> Result<()> { anyhow::bail!("Windows required") }

fn parse(data: &[u8]) -> Result<super::Config> {
    let cfg: super::Config = toml::from_str(std::str::from_utf8(data)?)
        .map_err(|_| anyhow!("Неверный формат настроек R2"))?;
    if cfg.bucket != "fotw-builds" || cfg.account_id.len() != 32 || !cfg.account_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!("Проверь идентификатор аккаунта и бакет");
    }
    Ok(cfg)
}

#[cfg(windows)]
pub fn config() -> Result<super::Config> {
    let data = std::fs::read(config_path()?).map_err(|_| anyhow!("Выполни configure с новыми реквизитами R2"))?;
    parse(&transform(&data, false).map_err(|e| anyhow!(e))?)
}
#[cfg(not(windows))]
pub fn config() -> Result<super::Config> { anyhow::bail!("Windows required") }

pub fn key() -> Result<String> {
    #[cfg(not(windows))]
    anyhow::bail!("Подпись настроена для Windows");
    #[cfg(windows)]
    {
        let home = std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow!("LOCALAPPDATA"))?;
        let file = std::path::PathBuf::from(home).join("Ramveric/ReleaseKeys/fotw-core-v1.dpapi");
        let key = String::from_utf8(transform(&std::fs::read(file)?, false).map_err(|e| anyhow!(e))?)?;
        let challenge = b"fotw-publish signing identity";
        fotw_core::verify(fotw_core::ALPHA_NEXT, challenge, &fotw_core::sign(&key, challenge)?)?;
        Ok(key)
    }
}

#[cfg(all(test,windows))]
#[test]
fn local_identity_if_requested() {
    if std::env::var_os("FOTW_CHECK_SIGNER").is_some() { assert!(key().is_ok()); }
}

//! Manual, signed launcher updates. Nothing here reads launcher settings.
use base64::{engine::general_purpose::STANDARD, Engine};
use fotw_core::LauncherRelease;
use reqwest::{redirect::Policy, Client, StatusCode, Url};
use sha2::{Digest, Sha256};
use std::time::Duration;

const KEY: &str = include_str!("../../../launcher/src-tauri/launcher.pub");
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str =
    "https://github.com/ramizdad28-jpg/fotw-launcher/releases/latest/download/latest.json";
const DOWNLOAD: &str = "https://github.com/ramizdad28-jpg/fotw-launcher/releases/download/v";
const SETUP: &str = "FOTW-Launcher-Setup.exe";
const MAX_JSON: usize = 64 * 1024;
const MAX_EXE: usize = 128 * 1024 * 1024;
const INVALID: &str = "Сведения об обновлении лаунчера не прошли проверку.";
const NETWORK: &str = "Не удалось получить обновление. Проверьте подключение к GitHub.";
const SIZE: &str = "Размер загруженного файла обновления не соответствует ожидаемому.";
const DAMAGED: &str = "Установщик повреждён или его подпись недействительна.";
const CHANGED: &str = "Доступная версия изменилась. Проверьте обновления ещё раз.";

// Match the stable release signer. In particular, 0.10.0 follows 0.9.9.
fn version(value: &str) -> Option<[u32; 3]> {
    let mut parts = value.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        *number = part.parse::<u32>().ok()?;
        if number.to_string() != part {
            return None;
        }
    }
    parts.next().is_none().then_some(numbers)
}

// Only the fixed latest.json endpoint may redirect through a version tag.
// GitHub then issues a temporary signed CDN URL. Never return that URL in errors.
fn redirect_allowed(origin: &Url, target: &Url) -> bool {
    const ASSETS: [&str; 2] = [
        "https://release-assets.githubusercontent.com/github-production-release-asset/1499508859/",
        "https://objects.githubusercontent.com/github-production-release-asset-2e65be/1499508859/",
    ];
    if target.fragment().is_some() {
        return false;
    }
    let url = target.as_str();
    if ASSETS.iter().any(|prefix| url.starts_with(*prefix)) {
        return true;
    }
    origin.as_str() == LATEST
        && url
            .strip_prefix(DOWNLOAD)
            .and_then(|tail| tail.strip_suffix("/latest.json"))
            .and_then(version)
            .is_some()
}

fn client() -> Result<Client, String> {
    let mut builder = Client::builder();
    let proxy = std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy"));
    if let Ok(value) = proxy {
        if !value.trim().is_empty() {
            let proxy = reqwest::Proxy::https(value.trim())
                .map_err(|_| NETWORK.to_owned())?
                .no_proxy(reqwest::NoProxy::from_env());
            builder = builder.proxy(proxy);
        }
    }
    builder
        .https_only(true)
        .user_agent(concat!("ramveric-launcher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .redirect(Policy::custom(|attempt| {
            let previous = attempt.previous();
            if previous.len() <= 3
                && previous
                    .first()
                    .is_some_and(|origin| redirect_allowed(origin, attempt.url()))
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(|_| NETWORK.to_owned())
}

fn size_limit(declared: Option<u64>, maximum: usize) -> Result<usize, String> {
    let size = declared.unwrap_or(maximum as u64);
    if size == 0 || size > maximum as u64 {
        return Err(SIZE.into());
    }
    Ok(size as usize)
}

async fn fetch(http: &Client, url: &str, max: usize, seconds: u64) -> Result<Vec<u8>, String> {
    let mut response = http
        .get(url)
        .timeout(Duration::from_secs(seconds))
        .send()
        .await
        .map_err(|_| NETWORK.to_owned())?;
    if response.status() != StatusCode::OK {
        return Err(NETWORK.into());
    }
    let declared = response.content_length();
    let limit = size_limit(declared, max)?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| NETWORK.to_owned())? {
        if chunk.len() > limit - data.len() {
            return Err(SIZE.into());
        }
        data.extend_from_slice(&chunk);
    }
    if data.is_empty() || declared.is_some_and(|n| n != data.len() as u64) {
        return Err(SIZE.into());
    }
    Ok(data)
}

// tools/sign-launcher.cjs signs exactly three fields, with no trailing newline.
// The UI only sees the authenticated version, never unsigned release notes.
fn authenticate(bytes: &[u8], key: &str, current: &str) -> Result<Option<LauncherRelease>, String> {
    let release: LauncherRelease = serde_json::from_slice(bytes).map_err(|_| INVALID.to_owned())?;
    let offered = version(&release.version).ok_or(INVALID)?;
    let installed = version(current).ok_or(INVALID)?;
    let expected_url = format!("{DOWNLOAD}{}/{SETUP}", release.version);
    if release.url != expected_url
        || release.sha256.len() != 64
        || !release.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || release.sha256 != release.sha256.to_ascii_lowercase()
        || !STANDARD.decode(&release.sig).is_ok_and(|s| s.len() == 64)
    {
        return Err(INVALID.into());
    }
    let message = format!("{}\n{}\n{}", release.version, release.url, release.sha256);
    fotw_core::verify(key, message.as_bytes(), &release.metadata_sig)
        .map_err(|_| INVALID.to_owned())?;
    Ok((offered > installed).then_some(release))
}

async fn latest(http: &Client) -> Result<Option<LauncherRelease>, String> {
    let bytes = fetch(http, LATEST, MAX_JSON, 20).await?;
    authenticate(&bytes, KEY, CURRENT)
}

pub async fn check() -> Result<Option<String>, String> {
    Ok(latest(&client()?).await?.map(|release| release.version))
}

// Check the DOS header, bounded PE header offset and COFF image flags.
// NSIS may use a 32-bit bootstrap even for a 64-bit launcher.
fn executable(bytes: &[u8]) -> bool {
    if bytes.len() < 64 || bytes.len() > MAX_EXE || !bytes.starts_with(b"MZ") {
        return false;
    }
    let mut offset = [0; 4];
    offset.copy_from_slice(&bytes[60..64]);
    let offset = u32::from_le_bytes(offset) as usize;
    let Some(header) = bytes.get(offset..).and_then(|data| data.get(..24)) else {
        return false;
    };
    let flags = u16::from_le_bytes([header[22], header[23]]);
    offset >= 64 && header.starts_with(b"PE\0\0") && flags & 0x2002 == 0x0002
}

fn verify_setup(release: &LauncherRelease, bytes: &[u8], key: &str) -> Result<(), String> {
    if !executable(bytes) {
        return Err(DAMAGED.into());
    }
    if format!("{:x}", Sha256::digest(bytes)) != release.sha256 {
        return Err(DAMAGED.into());
    }
    fotw_core::verify(key, bytes, &release.sig).map_err(|_| DAMAGED.to_owned())
}

pub async fn install(expected: &str) -> Result<(), String> {
    if !cfg!(windows) {
        return Err("Для установки требуется Windows.".to_owned());
    }
    static INSTALLING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = INSTALLING
        .try_lock()
        .map_err(|_| "Установщик уже загружается.".to_owned())?;
    if version(expected).ok_or(CHANGED)? <= version(CURRENT).ok_or(INVALID)? {
        return Err(CHANGED.into());
    }
    let http = client()?;
    let release = latest(&http)
        .await?
        .filter(|release| release.version == expected)
        .ok_or(CHANGED)?;
    let data = fetch(&http, &release.url, MAX_EXE, 240).await?;
    tokio::task::spawn_blocking(move || {
        verify_setup(&release, &data, KEY)?;
        start(&data).map_err(|_| "Не удалось запустить проверенный установщик.".to_owned())
    })
    .await
    .map_err(|_| "Не удалось завершить проверку установщика.".to_owned())?
}

#[cfg(not(windows))]
fn start(_: &[u8]) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn start(bytes: &[u8]) -> std::io::Result<()> {
    use std::fs::{File, OpenOptions};
    use std::io::{ErrorKind, Read, Write};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, Path, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    // Refuse links and hold directory handles without delete sharing until CreateProcess.
    fn lock_dir(path: &Path) -> std::io::Result<File> {
        let handle = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let md = handle.metadata()?;
        if !md.is_dir() || md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(ErrorKind::InvalidInput.into());
        }
        Ok(handle)
    }

    let temp = std::env::temp_dir();
    let drive = match temp.components().next() {
        Some(Component::Prefix(p)) if temp.is_absolute() => match p.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
            _ => return Err(ErrorKind::InvalidInput.into()),
        },
        _ => return Err(ErrorKind::InvalidInput.into()),
    };
    let volume = [drive as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: volume is a live, null-terminated drive root.
    if !matches!(unsafe { GetDriveTypeW(volume.as_ptr()) }, 2 | 3 | 6) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let parents: Vec<_> = temp.ancestors().collect();
    let mut locks = Vec::new();
    for parent in parents.into_iter().rev() {
        locks.push(lock_dir(parent)?);
    }

    // Use a fresh directory, never the game's location or an existing installer.
    let folder = tempfile::Builder::new()
        .prefix("ramveric-update-")
        .tempdir_in(&temp)?;
    let _folder_lock = lock_dir(folder.path())?;
    let path = folder.path().join(SETUP);
    {
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&path)?;
        writer.write_all(bytes)?;
        writer.sync_all()?;
    }

    // The writer had to close. Compare through the actual locked read handle,
    // with writes and renames denied through the call to CreateProcess.
    let mut locked = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    let md = locked.metadata()?;
    if !md.is_file()
        || md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || md.len() != bytes.len() as u64
        || std::fs::read_dir(folder.path())?.count() != 1
    {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut buf = [0; 16 * 1024];
    for expected in bytes.chunks(buf.len()) {
        locked.read_exact(&mut buf[..expected.len()])?;
        if &buf[..expected.len()] != expected {
            return Err(ErrorKind::InvalidData.into());
        }
    }
    let _child = std::process::Command::new(&path)
        .current_dir(folder.path())
        .spawn()?;
    // The installer may reopen its archive after the launcher exits.
    let _ = folder.keep();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0; 128];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 64;
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[86] = 2;
        bytes
    }

    fn signed(secret: &str, version: &str, bytes: &[u8]) -> LauncherRelease {
        let url = format!("{DOWNLOAD}{version}/{SETUP}");
        let sha256 = format!("{:x}", Sha256::digest(bytes));
        let metadata = format!("{version}\n{url}\n{sha256}");
        LauncherRelease {
            version: version.into(),
            url,
            sha256,
            sig: fotw_core::sign(secret, bytes).unwrap(),
            metadata_sig: fotw_core::sign(secret, metadata.as_bytes()).unwrap(),
            notes: String::new(),
        }
    }

    fn offer(release: &LauncherRelease, public: &str) -> Result<Option<LauncherRelease>, String> {
        let json = serde_json::to_vec(release).unwrap();
        authenticate(&json, public, "0.9.9")
    }

    #[test]
    fn only_canonical_numeric_versions() {
        assert_eq!(version("0.10.0"), Some([0, 10, 0]));
        for invalid in [
            "",
            "0.1",
            "v0.4.0",
            "0.04.0",
            "0.4.0 ",
            "0.4.0.1",
            "0.+4.0",
            "0.4.0-rc.1",
            "4294967296.0.0",
        ] {
            assert_eq!(version(invalid), None);
        }
    }

    #[test]
    fn authenticate_before_comparing_versions() {
        let (secret, public) = fotw_core::generate_key();
        let data = fixture();
        for old in ["0.9.8", "0.9.9"] {
            let mut release = signed(&secret, old, &data);
            assert!(offer(&release, &public).unwrap().is_none());
            release.metadata_sig.clear();
            assert!(offer(&release, &public).is_err());
        }
        let mut release = signed(&secret, "0.10.0", &data);
        let next = offer(&release, &public).unwrap().unwrap();
        assert_eq!(next.version, "0.10.0");
        assert!(verify_setup(&next, &data, &public).is_ok());
        release.sha256 = "f".repeat(64);
        assert!(offer(&release, &public).is_err());
    }

    #[test]
    fn reject_even_signed_unexpected_addresses() {
        let (secret, public) = fotw_core::generate_key();
        let mut release = signed(&secret, "0.10.0", &fixture());
        release.url.push_str("?override=1");
        let text = format!("{}\n{}\n{}", release.version, release.url, release.sha256);
        release.metadata_sig = fotw_core::sign(&secret, text.as_bytes()).unwrap();
        assert!(offer(&release, &public).is_err());
    }

    #[test]
    fn check_both_digest_and_installer_signature() {
        let (secret, public) = fotw_core::generate_key();
        let (other, _) = fotw_core::generate_key();
        let mut data = fixture();
        let mut release = signed(&secret, "1.0.0", &data);
        release.sig = fotw_core::sign(&other, &data).unwrap();
        assert!(verify_setup(&release, &data, &public).is_err());
        data[127] ^= 1;
        release.sig = fotw_core::sign(&secret, &data).unwrap();
        assert!(verify_setup(&release, &data, &public).is_err());
        data[87] = 0x20;
        assert!(!executable(&data));
        data[60..64].fill(0xff);
        assert!(!executable(&data));
        assert!(!executable(b"MZ"));
    }

    #[test]
    fn bodies_are_bounded_with_or_without_length() {
        assert_eq!(size_limit(None, MAX_EXE).unwrap(), MAX_EXE);
        assert_eq!(size_limit(Some(32), MAX_JSON).unwrap(), 32);
        assert!(size_limit(Some(0), MAX_EXE).is_err());
        assert!(size_limit(Some(u64::MAX), MAX_EXE).is_err());
        assert!(size_limit(Some(MAX_JSON as u64 + 1), MAX_JSON).is_err());
    }

    #[test]
    fn github_redirects_are_scoped_to_the_repository() {
        let latest = Url::parse(LATEST).unwrap();
        let tagged = Url::parse(&format!("{DOWNLOAD}0.4.0/latest.json")).unwrap();
        let setup = Url::parse(&format!("{DOWNLOAD}0.4.0/{SETUP}")).unwrap();
        assert!(redirect_allowed(&latest, &tagged));
        assert!(!redirect_allowed(&setup, &tagged));
        let cdn = "https://release-assets.githubusercontent.com/github-production-release-asset";
        let url = Url::parse(&format!("{cdn}/1499508859/asset?temporary=1")).unwrap();
        assert!(redirect_allowed(&setup, &url));
        for other in [
            url.as_str().replace("1499508859", "14995088590"),
            url.as_str().replace("https:", "http:"),
            url.as_str().replace(".com/", ".com.example/"),
            url.as_str().replace(".com/", ".com@example.com/"),
        ] {
            assert!(!redirect_allowed(&setup, &Url::parse(&other).unwrap()));
        }
    }
}

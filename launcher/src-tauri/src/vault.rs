//! Windows DPAPI, current user, separate entropy for each application.
use base64::{engine::general_purpose::STANDARD, Engine};
const PREFIX: &str = "dpapi:v1:";

#[cfg(windows)]
fn transform(data: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    use std::ptr::{null, null_mut};
    fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr() as *mut u8 }
    }
    if data.is_empty() || data.len() > 8192 { return Err("Invalid credential length".into()); }
    let input = blob(data);
    let entropy = blob(env!("CARGO_PKG_NAME").as_bytes());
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
#[cfg(not(windows))]
fn transform(_: &[u8], _: bool) -> Result<Vec<u8>, String> {
    Err("Хранилище ключей требует Windows".into())
}
pub fn seal(raw: &str) -> Result<String, String> {
    Ok(format!("{PREFIX}{}", STANDARD.encode(transform(raw.as_bytes(), true)?)))
}
pub fn open(value: &str) -> Result<String, String> {
    let encoded = value.strip_prefix(PREFIX).ok_or("Неверный формат ключа")?;
    let data = STANDARD.decode(encoded).map_err(|_| "Повреждён ключ")?;
    String::from_utf8(transform(&data, false)?).map_err(|_| "Повреждён ключ".into())
}
#[cfg(all(test, windows))]
#[test]
fn roundtrip() {
    let sealed = seal("test-secret").unwrap();
    assert!(!sealed.contains("test-secret"));
    assert_eq!(open(&sealed).unwrap(), "test-secret");
    assert!(open("dpapi:v1:AAAA").is_err());
}

//! Secrets (rephraser API keys, the Google sign-in token).
//!
//! Kept in the OS keychain: Keychain on macOS, the Secret Service (GNOME Keyring,
//! KWallet) on Linux. Where no keychain is available, for example a minimal Linux
//! desktop without a keyring daemon, they go to `secrets.json` in the data
//! folder instead, readable only by the user.

use std::collections::BTreeMap;
use std::path::PathBuf;

const SERVICE: &str = crate::APP_ID;

fn fallback_path() -> PathBuf {
    crate::settings::data_dir().join("secrets.json")
}

fn read_fallback() -> BTreeMap<String, String> {
    std::fs::read_to_string(fallback_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_fallback(map: &BTreeMap<String, String>) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(crate::settings::data_dir())?;
    let path = fallback_path();
    if map.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path)?;
    #[cfg(unix)]
    {
        // `mode` only applies when the file is created.
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(serde_json::to_string_pretty(map).unwrap().as_bytes())
}

fn entry(key: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(SERVICE, key).ok()
}

/// The stored secret, or `None` if there is none.
pub fn get(key: &str) -> Option<String> {
    if let Some(e) = entry(key) {
        match e.get_password() {
            Ok(v) => return Some(v),
            Err(keyring::Error::NoEntry) => {}
            Err(err) => eprintln!("devsticky: keychain read failed ({err}); trying the file"),
        }
    }
    read_fallback().remove(key)
}

/// Stores `value`; an empty value deletes the secret.
pub fn set(key: &str, value: &str) -> anyhow::Result<()> {
    if value.is_empty() {
        delete(key);
        return Ok(());
    }
    let in_keychain = match entry(key).map(|e| e.set_password(value)) {
        Some(Ok(())) => true,
        Some(Err(err)) => {
            eprintln!("devsticky: keychain unavailable ({err}); using a private file");
            false
        }
        None => false,
    };
    let mut map = read_fallback();
    if in_keychain {
        // Don't leave an older copy behind in the file.
        if map.remove(key).is_some() {
            write_fallback(&map)?;
        }
    } else {
        map.insert(key.to_string(), value.to_string());
        write_fallback(&map)?;
    }
    Ok(())
}

pub fn delete(key: &str) {
    if let Some(e) = entry(key) {
        let _ = e.delete_credential();
    }
    let mut map = read_fallback();
    if map.remove(key).is_some()
        && let Err(e) = write_fallback(&map)
    {
        eprintln!("devsticky: removing a secret failed: {e}");
    }
}

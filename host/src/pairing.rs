//! Remembering the Wi-Fi pairing code, so it is typed once per iPhone instead of
//! on every launch.
//!
//! Stored per UDID, in a plain JSON file under the user's config dir with mode
//! 0600. Not the keychain: the code is a per-device shared secret the user can
//! rotate from the phone at any moment (`ioscpyctl wifi rotate-pair`), so a
//! failed lookup is a normal case, not an error, and losing the file just means
//! typing it again.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};

fn store_path() -> Option<PathBuf> {
    let mut dir = crate::platform::config_dir()?;
    dir.push("pairings.json");
    Some(dir)
}

fn read_store() -> BTreeMap<String, String> {
    let Some(path) = store_path() else {
        return BTreeMap::new();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_store(store: &BTreeMap<String, String>) -> Result<()> {
    let path = store_path()
        .context("no config directory for this user, so the pairing code can't be saved")?;
    let text = serde_json::to_string_pretty(store)?;
    fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// The code saved for this device, if any.
pub fn load(udid: &str) -> Option<String> {
    read_store().remove(udid)
}

/// Save `code` for `udid`.
pub fn save(udid: &str, code: &str) -> Result<()> {
    let mut store = read_store();
    store.insert(udid.to_string(), code.to_string());
    write_store(&store)
}

/// Forget the code saved for `udid`. Returns whether there was one.
pub fn forget(udid: &str) -> bool {
    let mut store = read_store();
    let had = store.remove(udid).is_some();
    if had {
        let _ = write_store(&store);
    }
    had
}

/// A quick sanity check so an obvious typo fails before a round trip. The daemon
/// decides what is actually valid; this only catches "pasted the wrong thing".
pub fn looks_valid(code: &str) -> bool {
    // Any text is allowed: the code is compared as a string, so there is no reason
    // to insist on hex. Only a length floor, since a very short code is guessable.
    !code.trim().is_empty() && code.chars().count() >= 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_any_text() {
        assert!(looks_valid("6aa852ca29fec599"));
        assert!(looks_valid("my phone"));
        assert!(looks_valid("密码1234"));
        assert!(!looks_valid("abc"));
        assert!(!looks_valid(""));
        assert!(!looks_valid("   "));
    }
}

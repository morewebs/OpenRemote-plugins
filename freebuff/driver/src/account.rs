//! The commands of the manifest's `accounts`: `--login`, `--status` and
//! `--logout`.
//!
//! RMA gives every added account a folder and names it in
//! `FREEBUFF_CONFIG_DIR`, which Freebuff reads too. Freebuff keeps the token in
//! the system's credential store, one item per folder, and the profile beside
//! it in `credentials.json`. The driver reads the profile's id and never the
//! token.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::{probe, ptyproc};

const CREDENTIALS: &str = "credentials.json";
/// The service Freebuff files its token under.
const KEYCHAIN_SERVICE: &str = "freebuff-cli";

/// The profile Freebuff signs in as. The token is only looked for, so that it
/// is never held.
#[derive(Deserialize)]
struct Profile {
    id: Option<String>,
    email: Option<String>,
    #[serde(rename = "authToken")]
    token: Option<serde::de::IgnoredAny>,
    #[serde(rename = "tokenStore")]
    token_store: Option<String>,
}

#[derive(Deserialize)]
struct Credentials {
    default: Option<Profile>,
}

/// Who is signed in, by the text of `credentials.json`: `None` is nobody.
/// The error never quotes the file.
fn signed_in(credentials: Option<&str>) -> Result<Option<String>, String> {
    let Some(text) = credentials else {
        return Ok(None);
    };
    let unreadable = || "Freebuff's sign-in could not be read".to_string();
    let read: Credentials = serde_json::from_str(text).map_err(|_| unreadable())?;
    let Some(profile) = read.default else {
        return Ok(None);
    };
    if profile.token.is_none() && profile.token_store.as_deref() != Some("keychain") {
        return Ok(None);
    }
    profile
        .id
        .or_else(|| profile.email.map(|email| email.to_lowercase()))
        .filter(|who| !who.trim().is_empty())
        .map(Some)
        .ok_or_else(unreadable)
}

/// The account RMA started this driver on. Without one these commands would
/// work on the person's own sign-in, so they refuse.
fn folder() -> Result<PathBuf, String> {
    probe::account_dir()
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| "FREEBUFF_CONFIG_DIR names no account folder".to_string())
}

/// One JSON line: `{"signed_in": bool, "identity": string|null}`.
pub fn status() -> Result<(), String> {
    let text = match std::fs::read_to_string(folder()?.join(CREDENTIALS)) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("Freebuff's sign-in could not be read: {err}")),
    };
    let who = signed_in(text.as_deref())?;
    println!(
        "{}",
        serde_json::json!({ "signed_in": who.is_some(), "identity": who })
    );
    Ok(())
}

/// Freebuff's own `freebuff login`: it prints its page, waits for the sign-in
/// there and exits.
pub fn login() -> Result<(), String> {
    let folder = folder()?;
    let exe = probe::usable_cli()?.exe;
    bring_settings(&folder);
    let mut command = Command::new(&exe);
    command
        .arg("login")
        .current_dir(&folder)
        .envs(ptyproc::found_proxy())
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let status = command
        .status()
        .map_err(|err| format!("could not run {}: {err}", exe.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err("Freebuff did not sign in".into())
    }
}

/// A new account starts on the person's own settings. What cannot be brought
/// never stops a sign-in.
fn bring_settings(folder: &Path) {
    let target = folder.join("settings.json");
    if target.exists() {
        return;
    }
    let own = probe::install_dir().map(|dir| dir.join("settings.json"));
    let Some(text) = own.and_then(|own| std::fs::read_to_string(own).ok()) else {
        return;
    };
    if let Some(settings) = shared_settings(&text) {
        if let Err(err) = std::fs::write(target, settings) {
            eprintln!("freebuff-driver: could not bring Freebuff's settings: {err}");
        }
    }
}

/// The settings without the connection to the person's own model key: an
/// account runs on its own sign-in only.
fn shared_settings(text: &str) -> Option<String> {
    let mut settings: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(text).ok()?;
    settings.retain(|name, _| !name.starts_with("byok"));
    serde_json::to_string_pretty(&settings).ok()
}

/// Removes the token and the profile. Freebuff has no command for it outside
/// its own screen.
pub fn logout() -> Result<(), String> {
    let folder = folder()?;
    let token = forget_token(&keychain_item(&folder));
    let profile = remove_profile(&folder);
    token.and(profile)
}

/// `credentials.json`, and a copy that a write cut short left beside it. The
/// chats in the folder stay.
fn remove_profile(folder: &Path) -> Result<(), String> {
    let failed = |err: std::io::Error| format!("Freebuff's sign-in could not be removed: {err}");
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(failed(err)),
    };
    for entry in entries {
        let entry = entry.map_err(failed)?;
        if entry.file_name().to_string_lossy().starts_with(CREDENTIALS) {
            std::fs::remove_file(entry.path()).map_err(failed)?;
        }
    }
    Ok(())
}

/// The name Freebuff gives the item: the path of its `credentials.json`, with
/// the system's own separators. Bun puts the service in front of it.
fn keychain_item(folder: &Path) -> String {
    let path = folder.components().collect::<PathBuf>().join(CREDENTIALS);
    format!("{KEYCHAIN_SERVICE}/{}", path.display())
}

/// Deletes the item without reading it. None there is what was asked for.
#[cfg(windows)]
fn forget_token(item: &str) -> Result<(), String> {
    const CRED_TYPE_GENERIC: u32 = 1;
    const ERROR_NOT_FOUND: i32 = 1168;

    #[link(name = "advapi32")]
    extern "system" {
        fn CredDeleteW(target: *const u16, kind: u32, flags: u32) -> i32;
    }

    let target: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `target` ends with a zero and outlives the call, which only
    // reads it.
    if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_NOT_FOUND) {
        return Ok(());
    }
    Err(format!(
        "Freebuff's token could not be removed from Windows Credential Manager: {err}"
    ))
}

/// This plugin ships for Windows only.
#[cfg(not(windows))]
fn forget_token(_item: &str) -> Result<(), String> {
    Err("Freebuff's token can only be removed on Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_names_the_account_and_never_its_token() {
        let who = |text: &str| signed_in(Some(text));
        let id = |id: &str| Ok(Some(id.to_string()));
        assert_eq!(signed_in(None), Ok(None));
        assert_eq!(
            who(r#"{"default":{"id":"u-1","email":"a@example.com","authToken":"made-up"}}"#),
            id("u-1")
        );
        assert_eq!(
            who(r#"{"default":{"id":"u-1","email":"a@example.com","tokenStore":"keychain"}}"#),
            id("u-1")
        );
        assert_eq!(
            who(r#"{"default":{"email":"A@Example.com","authToken":"made-up"}}"#),
            id("a@example.com")
        );
        for signed_out in [
            "{}",
            r#"{"other":{"authToken":"made-up"}}"#,
            r#"{"default":{"id":"u-1","email":"a@example.com"}}"#,
        ] {
            assert_eq!(who(signed_out), Ok(None), "{signed_out}");
        }
        // Neither an unreadable file nor a nameless login is "signed out".
        for unclear in ["", "{", r#"{"default":{"authToken":"made-up"}}"#] {
            let refused = who(unclear).unwrap_err();
            assert!(!refused.contains("made-up"), "{refused}");
        }
    }

    #[test]
    fn an_account_gets_the_settings_without_another_key() {
        let own =
            r#"{"freebuffModel":"m","byokConnection":{"id":"c"},"byokReasoningEffort":"low"}"#;
        let brought = shared_settings(own).unwrap();
        let brought: serde_json::Value = serde_json::from_str(&brought).unwrap();
        assert_eq!(brought, serde_json::json!({ "freebuffModel": "m" }));
        assert!(shared_settings("not json").is_none());
    }

    #[test]
    fn a_logout_leaves_the_chats() {
        let folder = std::env::temp_dir().join(format!("freebuff-logout-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("projects")).unwrap();
        for name in [CREDENTIALS, "credentials.json.7.tmp", "settings.json"] {
            std::fs::write(folder.join(name), "{}").unwrap();
        }
        remove_profile(&folder).unwrap();
        remove_profile(&folder).unwrap();
        let mut left: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(left, ["projects", "settings.json"]);
        remove_profile(&folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_token_is_found_by_the_name_freebuff_gives_it() {
        assert_eq!(
            keychain_item(Path::new(r"C:\data/app-accounts\\freebuff")),
            r"freebuff-cli/C:\data\app-accounts\freebuff\credentials.json"
        );
        // A name nothing was ever saved under.
        assert_eq!(forget_token("freebuff-cli/made-up-for-a-test"), Ok(()));
    }
}

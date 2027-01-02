//! Server settings in a small JSON file; the password or API key lives in the
//! OS credential store (Windows Credential Manager, macOS Keychain, Secret Service).

use crate::provider::{SourceId, SourceKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// One configured music source, as it is stored in `config.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceConfig {
    pub id: SourceId,
    pub kind: SourceKind,
    pub server: String,
    pub user: String,
    /// A friendlier name for the switcher, such as a Spotify display name.
    #[serde(default)]
    pub label: Option<String>,
    /// The stored secret is an OpenSubsonic API key, not a password.
    #[serde(default)]
    pub api_key: bool,
}

// Serialize rotation with sign-in and sign-out. Never hold this lock over network I/O.
static SECRET_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl SourceConfig {
    pub fn new(kind: SourceKind, server: &str, user: &str, api_key: bool) -> Self {
        let server = normalize_server(server);
        let id = Self::derive_id(kind, &server, user);
        Self {
            id,
            kind,
            server,
            user: user.to_string(),
            label: None,
            api_key,
        }
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// A stable id for the identity, so signing in again updates the same source.
    pub fn derive_id(kind: SourceKind, server: &str, user: &str) -> SourceId {
        let digest = md5::compute(format!("{}:{}:{}", kind.slug(), server, user));
        let hex = format!("{digest:x}");
        SourceId::new(format!("{}-{}", kind.slug(), &hex[..8]))
    }

    /// The id for this identity, suffixing `-2`, `-3`, … if another source already took it.
    pub fn unique_id(
        kind: SourceKind,
        server: &str,
        user: &str,
        existing: &[SourceConfig],
    ) -> SourceId {
        if let Some(found) = existing
            .iter()
            .find(|s| s.kind == kind && s.server == server && s.user == user)
        {
            return found.id.clone();
        }
        let base = Self::derive_id(kind, server, user);
        if !existing.iter().any(|s| s.id == base) {
            return base;
        }
        for n in 2..=u32::MAX {
            let candidate = SourceId::new(format!("{}-{n}", base.as_str()));
            if !existing.iter().any(|s| s.id == candidate) {
                return candidate;
            }
        }
        base
    }

    /// What the source switcher shows: a stored label, the account for a streaming
    /// service, or the server for Subsonic.
    pub fn name(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        if self.kind == SourceKind::Spotify {
            return "Spotify".to_owned();
        }
        if self.kind != SourceKind::Subsonic {
            return self.user.clone();
        }
        let server = self.server.trim_end_matches('/');
        let server = server
            .strip_prefix("https://")
            .or_else(|| server.strip_prefix("http://"))
            .unwrap_or(server);
        server.to_string()
    }

    /// The key its secret is filed under, unchanged from the single-server version.
    pub fn secret_key(&self) -> String {
        format!("{}@{}", self.user, self.server)
    }

    pub fn secret(&self) -> Result<String> {
        if let Some(path) = dev_secrets_path() {
            warn_dev_secrets();
            let mut secrets: HashMap<String, String> = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            if let Some(secret) = secrets.get(&self.secret_key()) {
                return Ok(secret.clone());
            }
            // Move an existing Keychain secret over once, so a rebuild does not force the
            // password to be typed again. The Keychain may ask once for this binary.
            let secret = keyring_get(&self.secret_key())
                .context("no saved password, run `LARPlayer login`")?;
            secrets.insert(self.secret_key(), secret.clone());
            write_dev_secrets(&path, &secrets)?;
            return Ok(secret);
        }
        keyring_get(&self.secret_key())
    }

    pub fn set_secret(&self, secret: &str) -> Result<()> {
        let _guard = SECRET_WRITES.lock().unwrap();
        self.write_secret(secret)
    }

    pub fn rotate_secret(&self, current: impl FnOnce(&str) -> bool, updated: &str) -> Result<()> {
        let _guard = SECRET_WRITES.lock().unwrap();
        anyhow::ensure!(current(&self.secret()?), "account changed while renewing the session");
        self.write_secret(updated)
    }

    fn write_secret(&self, secret: &str) -> Result<()> {
        if let Some(path) = dev_secrets_path() {
            warn_dev_secrets();
            let mut secrets: HashMap<String, String> = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            secrets.insert(self.secret_key(), secret.to_owned());
            write_dev_secrets(&path, &secrets)?;
            return Ok(());
        }
        keyring_set(KEYRING, &self.secret_key(), secret)
    }

    pub fn forget_secret(&self) -> Result<()> {
        delete_app_secret(&self.secret_key());
        Ok(())
    }
}

/// Reads an integration secret (e.g. ListenBrainz token or Last.fm session key) from the OS
/// credential store, or `dev-secrets.json` when `LARPLAYER_DEV_SECRETS` is set.
pub fn read_app_secret(key: &str) -> Option<String> {
    if let Some(path) = dev_secrets_path() {
        warn_dev_secrets();
        let secrets: HashMap<String, String> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        return secrets.get(key).cloned().filter(|s| !s.is_empty());
    }
    keyring_get(key).ok().filter(|s| !s.is_empty())
}

/// Stores an integration secret in the OS credential store (or `dev-secrets.json`).
pub fn write_app_secret(key: &str, secret: &str) -> Result<()> {
    let _guard = SECRET_WRITES.lock().unwrap();
    if let Some(path) = dev_secrets_path() {
        warn_dev_secrets();
        let mut secrets: HashMap<String, String> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        secrets.insert(key.to_owned(), secret.to_owned());
        write_dev_secrets(&path, &secrets)?;
        return Ok(());
    }
    keyring_set(KEYRING, key, secret)
}

/// Removes an integration secret from the OS credential store (or `dev-secrets.json`).
pub fn delete_app_secret(key: &str) {
    let _guard = SECRET_WRITES.lock().unwrap();
    if let Some(path) = dev_secrets_path() {
        let mut secrets: HashMap<String, String> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        secrets.remove(key);
        let _ = write_dev_secrets(&path, &secrets);
        keyring_forget(key);
        return;
    }
    keyring_forget(key);
}

/// Where passwords are kept in the OS store.
const KEYRING: &str = "LARPlayer";
/// The app's old name, and its folder: what it kept under it moves over on first use.
const OLD_NAME: &str = "candycane";

/// Open the native store on first use and share it across all accounts.
fn keyring_entry(service: &str, key: &str) -> keyring_core::Result<keyring_core::Entry> {
    #[cfg(target_os = "macos")]
    use apple_native_keyring_store::keychain::Store;
    use keyring_core::api::CredentialStoreApi;
    use std::sync::{Arc, LazyLock};
    #[cfg(windows)]
    use windows_native_keyring_store::Store;
    #[cfg(all(unix, not(target_os = "macos")))]
    use zbus_secret_service_keyring_store::Store;

    static STORE: LazyLock<keyring_core::Result<Arc<Store>>> = LazyLock::new(Store::new);
    let store = STORE
        .as_ref()
        .map_err(|_| keyring_core::Error::NoDefaultStore)?;
    store.build(service, key, None)
}

/// Windows Credential Manager takes 2560 bytes of UTF-16 an entry, less than a Tidal session or
/// a set of YouTube cookies can need, so a longer secret is kept in pieces of this many units.
#[cfg(any(not(target_os = "macos"), test))]
const PIECE: usize = 1200;
/// What the main entry holds when the secret is in pieces, followed by how many there are.
#[cfg(not(target_os = "macos"))]
const PIECES: &str = "larplayer-pieces:";

#[cfg(not(target_os = "macos"))]
fn piece_key(key: &str, n: usize) -> String {
    format!("{key}#{n}")
}

/// Cuts a secret between characters, into pieces of at most `PIECE` UTF-16 units.
#[cfg(any(not(target_os = "macos"), test))]
fn pieces(secret: &str) -> Vec<&str> {
    let (mut cut, mut start, mut units) = (Vec::new(), 0, 0);
    for (at, char) in secret.char_indices() {
        if units + char.len_utf16() > PIECE {
            cut.push(&secret[start..at]);
            (start, units) = (at, 0);
        }
        units += char.len_utf16();
    }
    cut.push(&secret[start..]);
    cut
}

// ponytail: replacing a secret in pieces isn't atomic, so quitting halfway means signing in
// again; write each generation under its own keys if that ever happens.
#[cfg(not(target_os = "macos"))]
fn keyring_set(service: &str, key: &str, secret: &str) -> Result<()> {
    let cut = if cfg!(windows) {
        pieces(secret)
    } else {
        vec![secret]
    };
    let used = if cut.len() == 1 {
        keyring_entry(service, key)?.set_password(secret)?;
        0
    } else {
        for (n, piece) in cut.iter().enumerate() {
            keyring_entry(service, &piece_key(key, n))?.set_password(piece)?;
        }
        keyring_entry(service, key)?.set_password(&format!("{PIECES}{}", cut.len()))?;
        cut.len()
    };
    forget_pieces(service, key, used);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn keyring_read(service: &str, key: &str) -> Result<String> {
    let head = keyring_entry(service, key)?.get_password()?;
    let Some(count) = head
        .strip_prefix(PIECES)
        .and_then(|n| n.parse::<usize>().ok())
    else {
        return Ok(head);
    };
    (0..count)
        .map(|n| Ok(keyring_entry(service, &piece_key(key, n))?.get_password()?))
        .collect()
}

/// Deletes the pieces from `from` on, up to the first that isn't there.
#[cfg(not(target_os = "macos"))]
fn forget_pieces(service: &str, key: &str, from: usize) {
    if cfg!(windows) {
        for n in from.. {
            let gone = keyring_entry(service, &piece_key(key, n))
                .and_then(|entry| entry.delete_credential());
            if gone.is_err() {
                break;
            }
        }
    }
}

/// A saved password, moved over from under the app's old name the first time it's read.
#[cfg(not(target_os = "macos"))]
fn keyring_get(key: &str) -> Result<String> {
    if let Ok(secret) = keyring_read(KEYRING, key) {
        return Ok(secret);
    }
    let secret = keyring_read(OLD_NAME, key)?;
    keyring_set(KEYRING, key, &secret)?;
    keyring_entry(OLD_NAME, key)?.delete_credential().ok();
    Ok(secret)
}

/// Forgets a password under both names.
#[cfg(not(target_os = "macos"))]
fn keyring_forget(key: &str) {
    for service in [KEYRING, OLD_NAME] {
        if let Ok(entry) = keyring_entry(service, key) {
            entry.delete_credential().ok();
        }
        forget_pieces(service, key, 0);
    }
}

/// On macOS, Keychain ACL prompts are per-item, so ad-hoc builds used to prompt once for every
/// configured account. Keeping all accounts in a single Keychain item (cached in memory for the
/// process) reduces that to a single prompt across all sources while automatically migrating any
/// existing per-source items.
#[cfg(any(target_os = "macos", test))]
mod mac_vault {
    use super::*;
    use std::sync::{Mutex, PoisonError};

    pub const ACCOUNT: &str = "credentials";

    pub trait Store {
        fn read(&self, service: &str, key: &str) -> Result<Option<String>>;
        fn write(&self, service: &str, key: &str, value: &str) -> Result<()>;
        fn delete(&self, service: &str, key: &str);
    }

    pub struct Vault<S> {
        store: S,
        cache: Mutex<Option<HashMap<String, String>>>,
    }

    impl<S: Store> Vault<S> {
        pub const fn new(store: S) -> Self {
            Self {
                store,
                cache: Mutex::new(None),
            }
        }

        fn load<'a>(
            &self,
            cache: &'a mut Option<HashMap<String, String>>,
        ) -> Result<&'a mut HashMap<String, String>> {
            if cache.is_none() {
                let map = match self.store.read(KEYRING, ACCOUNT)? {
                    Some(raw) => serde_json::from_str::<HashMap<String, String>>(&raw)
                        .context("reading Keychain credential vault")?,
                    None => HashMap::new(),
                };
                *cache = Some(map);
            }
            Ok(cache.as_mut().expect("initialized above"))
        }

        pub fn get(&self, key: &str) -> Result<String> {
            let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            let map = self.load(&mut cache)?;
            if let Some(secret) = map.get(key) {
                return Ok(secret.clone());
            }
            // Migrate an existing per-source Keychain item into the single vault item.
            let secret = match self.store.read(KEYRING, key)? {
                Some(secret) => secret,
                None => self
                    .store
                    .read(OLD_NAME, key)?
                    .context("no saved password")?,
            };
            map.insert(key.to_owned(), secret.clone());
            let written = serde_json::to_string(map)
                .map_err(anyhow::Error::from)
                .and_then(|json| self.store.write(KEYRING, ACCOUNT, &json));
            match written {
                Ok(()) => {
                    self.store.delete(KEYRING, key);
                    self.store.delete(OLD_NAME, key);
                }
                Err(err) => {
                    map.remove(key);
                    eprintln!("LARPlayer: could not migrate credential into Keychain vault: {err:#}");
                }
            }
            Ok(secret)
        }

        pub fn set(&self, key: &str, secret: &str) -> Result<()> {
            let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            let map = self.load(&mut cache)?;
            let previous = map.insert(key.to_owned(), secret.to_owned());
            let json = match serde_json::to_string(map) {
                Ok(json) => json,
                Err(err) => {
                    restore(map, key, previous);
                    return Err(err.into());
                }
            };
            if let Err(err) = self.store.write(KEYRING, ACCOUNT, &json) {
                restore(map, key, previous);
                return Err(err);
            }
            self.store.delete(KEYRING, key);
            self.store.delete(OLD_NAME, key);
            Ok(())
        }

        pub fn forget(&self, key: &str) {
            let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Ok(map) = self.load(&mut cache)
                && map.remove(key).is_some()
            {
                if map.is_empty() {
                    self.store.delete(KEYRING, ACCOUNT);
                } else if let Ok(json) = serde_json::to_string(map) {
                    let _ = self.store.write(KEYRING, ACCOUNT, &json);
                }
            }
            self.store.delete(KEYRING, key);
            self.store.delete(OLD_NAME, key);
        }
    }

    fn restore(map: &mut HashMap<String, String>, key: &str, previous: Option<String>) {
        match previous {
            Some(old) => {
                map.insert(key.to_owned(), old);
            }
            None => {
                map.remove(key);
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub struct KeychainStore;

    #[cfg(target_os = "macos")]
    impl Store for KeychainStore {
        fn read(&self, service: &str, key: &str) -> Result<Option<String>> {
            match keyring_entry(service, key)?.get_password() {
                Ok(secret) => Ok(Some(secret)),
                Err(keyring_core::Error::NoEntry) => Ok(None),
                Err(err) => Err(err.into()),
            }
        }

        fn write(&self, service: &str, key: &str, value: &str) -> Result<()> {
            keyring_entry(service, key)?.set_password(value)?;
            Ok(())
        }

        fn delete(&self, service: &str, key: &str) {
            if let Ok(entry) = keyring_entry(service, key) {
                entry.delete_credential().ok();
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub static VAULT: Vault<KeychainStore> = Vault::new(KeychainStore);
}

#[cfg(target_os = "macos")]
fn keyring_set(_service: &str, key: &str, secret: &str) -> Result<()> {
    mac_vault::VAULT.set(key, secret)
}

#[cfg(target_os = "macos")]
fn keyring_get(key: &str) -> Result<String> {
    mac_vault::VAULT.get(key)
}

#[cfg(target_os = "macos")]
fn keyring_forget(key: &str) {
    mac_vault::VAULT.forget(key);
}

/// The development secret file, used while `LARPLAYER_DEV_SECRETS` is set so a rebuild
/// never asks the OS store for access. Testing only: the file is plain text.
fn dev_secrets_path() -> Option<PathBuf> {
    std::env::var_os("LARPLAYER_DEV_SECRETS").map(|_| dir().join("dev-secrets.json"))
}

fn warn_dev_secrets() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        eprintln!(
            "LARPlayer: LARPLAYER_DEV_SECRETS is set; credentials live in plain-text dev-secrets.json"
        );
    });
}

fn write_dev_secrets(path: &std::path::Path, secrets: &HashMap<String, String>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(secrets)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

/// The v2 config: every stored source and the one the app shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourcesConfig {
    #[serde(default = "current_version")]
    pub version: u32,
    #[serde(default)]
    pub sources: Vec<SourceConfig>,
    #[serde(default)]
    pub active: Option<SourceId>,
    /// The stored file held more than could be read: the next save keeps a copy of it first.
    #[serde(skip)]
    pub incomplete: bool,
}

fn current_version() -> u32 {
    2
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self {
            version: 2,
            sources: Vec::new(),
            active: None,
            incomplete: false,
        }
    }
}

/// The fields a v1 file or a v2 file can carry, so one parse migrates both.
#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredConfig {
    version: u32,
    sources: Vec<SourceConfig>,
    active: Option<SourceId>,
    server: Option<String>,
    user: Option<String>,
    api_key: bool,
}

impl SourcesConfig {
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        let raw: StoredConfig = serde_json::from_slice(bytes)?;
        if raw.version >= 2 || !raw.sources.is_empty() {
            return Ok(Self {
                sources: raw.sources,
                active: raw.active,
                ..Self::default()
            });
        }
        match (raw.server, raw.user) {
            (Some(server), Some(user)) => {
                let source = SourceConfig::new(SourceKind::Subsonic, &server, &user, raw.api_key);
                Ok(Self {
                    sources: vec![source.clone()],
                    active: Some(source.id),
                    ..Self::default()
                })
            }
            _ => Ok(Self::default()),
        }
    }

    /// The stored accounts, or `None` before any were stored. A file that can't be read in
    /// full gives what it can, marked `incomplete`, and is left as it is.
    pub fn load() -> Option<Self> {
        Self::load_from(&path())
    }

    fn load_from(path: &std::path::Path) -> Option<Self> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                eprintln!("config: cannot read {}: {error}", path.display());
                return Some(Self { incomplete: true, ..Self::default() });
            }
        };
        let migrated = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| value.get("version").and_then(serde_json::Value::as_u64))
            .unwrap_or(0)
            < 2;
        let mut config = match Self::from_json(&bytes) {
            Ok(config) => config,
            Err(error) => {
                eprintln!("config: {} is damaged: {error:#}", path.display());
                return Some(Self::salvage(&bytes));
            }
        };
        if migrated && let Err(error) = config.save_to(path) {
            eprintln!("config: cannot write the migrated file: {error:#}");
        }
        Some(config)
    }

    /// The accounts a damaged file still holds. Each is read on its own, so one this version
    /// can't read doesn't take the others with it.
    fn salvage(bytes: &[u8]) -> Self {
        let file: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
        let sources = file["sources"].as_array().into_iter().flatten();
        Self {
            sources: sources
                .filter_map(|source| serde_json::from_value(source.clone()).ok())
                .collect(),
            active: serde_json::from_value(file["active"].clone()).unwrap_or_default(),
            incomplete: true,
            ..Self::default()
        }
    }

    pub fn save(&mut self) -> Result<()> {
        self.save_to(&path())
    }

    fn save_to(&mut self, path: &std::path::Path) -> Result<()> {
        if self.incomplete {
            match std::fs::read(path) {
                Ok(old) => replace(&path.with_extension(format!("{}.bak", fastrand::u64(..))), &old)
                    .with_context(|| format!("keeping a copy of {}", path.display()))?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
            }
        }
        replace(path, &serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))?;
        self.incomplete = false;
        Ok(())
    }

    pub fn source(&self, id: &SourceId) -> Option<&SourceConfig> {
        self.sources.iter().find(|source| source.id == *id)
    }

    pub fn active_source(&self) -> Option<&SourceConfig> {
        self.active.as_ref().and_then(|id| self.source(id))
    }

    /// Adds a source, replacing the same identity in place so re-signing in does not duplicate it.
    pub fn upsert(&mut self, mut source: SourceConfig) {
        if let Some(existing) = self
            .sources
            .iter()
            .find(|s| s.kind == source.kind && s.server == source.server && s.user == source.user)
        {
            source.id = existing.id.clone();
            if let Some(slot) = self.sources.iter_mut().find(|s| s.id == source.id) {
                *slot = source;
            }
            return;
        }
        if self.sources.iter().any(|s| s.id == source.id) {
            source.id =
                SourceConfig::unique_id(source.kind, &source.server, &source.user, &self.sources);
        }
        self.sources.push(source);
    }

    pub fn remove(&mut self, id: &SourceId) {
        self.sources.retain(|source| source.id != *id);
        if self.active.as_ref() == Some(id) {
            self.active = self.sources.first().map(|source| source.id.clone());
        }
    }
}

#[cfg(test)]
mod sources_config_tests {
    use super::*;

    #[test]
    fn a_long_secret_is_cut_to_what_windows_takes() {
        let secret = "a😀é".repeat(1000);
        let cut = pieces(&secret);
        assert!(cut.iter().all(|p| p.encode_utf16().count() <= PIECE));
        assert_eq!(cut.concat(), secret);
        assert_eq!(pieces(""), [""]);
    }

    #[derive(Default)]
    struct MemoryStore {
        items: std::sync::Mutex<HashMap<(String, String), String>>,
        reads: std::sync::Mutex<Vec<(String, String)>>,
        deny_reads: std::sync::atomic::AtomicBool,
        deny_writes: std::sync::atomic::AtomicBool,
    }

    impl MemoryStore {
        fn seed(&self, service: &str, key: &str, value: &str) {
            self.items
                .lock()
                .unwrap()
                .insert((service.to_owned(), key.to_owned()), value.to_owned());
        }

        fn contains(&self, service: &str, key: &str) -> bool {
            self.items
                .lock()
                .unwrap()
                .contains_key(&(service.to_owned(), key.to_owned()))
        }

        fn read_count(&self, service: &str, key: &str) -> usize {
            self.reads
                .lock()
                .unwrap()
                .iter()
                .filter(|(s, k)| s == service && k == key)
                .count()
        }
    }

    impl mac_vault::Store for std::sync::Arc<MemoryStore> {
        fn read(&self, service: &str, key: &str) -> Result<Option<String>> {
            self.reads
                .lock()
                .unwrap()
                .push((service.to_owned(), key.to_owned()));
            if self.deny_reads.load(std::sync::atomic::Ordering::Relaxed) {
                anyhow::bail!("user denied keychain access");
            }
            Ok(self
                .items
                .lock()
                .unwrap()
                .get(&(service.to_owned(), key.to_owned()))
                .cloned())
        }

        fn write(&self, service: &str, key: &str, value: &str) -> Result<()> {
            if self.deny_writes.load(std::sync::atomic::Ordering::Relaxed) {
                anyhow::bail!("keychain write refused");
            }
            self.items
                .lock()
                .unwrap()
                .insert((service.to_owned(), key.to_owned()), value.to_owned());
            Ok(())
        }

        fn delete(&self, service: &str, key: &str) {
            self.items
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), key.to_owned()));
        }
    }

    #[test]
    fn mac_vault_reads_keychain_only_once_for_all_accounts() {
        let store = std::sync::Arc::new(MemoryStore::default());
        let initial = HashMap::from([
            ("a@https://subsonic.test".to_owned(), "pw1".to_owned()),
            ("b@https://music.youtube.com".to_owned(), "pw2".to_owned()),
            ("c@https://api.spotify.com".to_owned(), "pw3".to_owned()),
        ]);
        store.seed(KEYRING, mac_vault::ACCOUNT, &serde_json::to_string(&initial).unwrap());

        let vault = mac_vault::Vault::new(store.clone());
        assert_eq!(vault.get("a@https://subsonic.test").unwrap(), "pw1");
        assert_eq!(vault.get("b@https://music.youtube.com").unwrap(), "pw2");
        assert_eq!(vault.get("c@https://api.spotify.com").unwrap(), "pw3");
        assert_eq!(store.read_count(KEYRING, mac_vault::ACCOUNT), 1);
    }

    #[test]
    fn mac_vault_migrates_legacy_items_and_cleans_them_up() {
        let store = std::sync::Arc::new(MemoryStore::default());
        store.seed(KEYRING, "a@https://subsonic.test", "pw1");
        store.seed(OLD_NAME, "b@https://music.youtube.com", "pw2");

        let vault = mac_vault::Vault::new(store.clone());
        assert_eq!(vault.get("a@https://subsonic.test").unwrap(), "pw1");
        assert_eq!(vault.get("b@https://music.youtube.com").unwrap(), "pw2");
        assert!(!store.contains(KEYRING, "a@https://subsonic.test"));
        assert!(!store.contains(OLD_NAME, "b@https://music.youtube.com"));
        assert!(store.contains(KEYRING, mac_vault::ACCOUNT));

        // Next launch reads both accounts from the single vault item with one Keychain lookup.
        let fresh = mac_vault::Vault::new(store.clone());
        assert_eq!(fresh.get("a@https://subsonic.test").unwrap(), "pw1");
        assert_eq!(fresh.get("b@https://music.youtube.com").unwrap(), "pw2");
        assert_eq!(store.read_count(KEYRING, mac_vault::ACCOUNT), 2);
    }

    #[test]
    fn mac_vault_never_clobbers_on_denied_read_and_deletes_when_empty() {
        let store = std::sync::Arc::new(MemoryStore::default());
        let initial = HashMap::from([("a@https://subsonic.test".to_owned(), "pw1".to_owned())]);
        store.seed(KEYRING, mac_vault::ACCOUNT, &serde_json::to_string(&initial).unwrap());
        store.deny_reads.store(true, std::sync::atomic::Ordering::Relaxed);

        let vault = mac_vault::Vault::new(store.clone());
        assert!(vault.get("a@https://subsonic.test").is_err());
        assert!(vault.set("b@https://api.spotify.com", "pw2").is_err());

        // Allowing reads afterwards sees the untouched original item.
        store.deny_reads.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(vault.get("a@https://subsonic.test").unwrap(), "pw1");

        // Write failure rolls back in-memory cache.
        store.deny_writes.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(vault.set("a@https://subsonic.test", "bad").is_err());
        assert_eq!(vault.get("a@https://subsonic.test").unwrap(), "pw1");

        // Forgetting the last account deletes the vault item.
        store.deny_writes.store(false, std::sync::atomic::Ordering::Relaxed);
        vault.forget("a@https://subsonic.test");
        assert!(!store.contains(KEYRING, mac_vault::ACCOUNT));
    }

    #[cfg(windows)]
    #[test]
    fn windows_keeps_a_long_secret_and_cleans_up_after_it() {
        let (service, key) = ("LARPlayer-test", format!("pieces-{}", std::process::id()));
        let entry = |n| keyring_entry(service, &piece_key(&key, n)).unwrap();
        let long = "x".repeat(5000);
        keyring_set(service, &key, &long).unwrap();
        let read = keyring_read(service, &key).unwrap();
        keyring_set(service, &key, "short").unwrap();
        let short = keyring_read(service, &key).unwrap();
        let left = entry(0).get_password();
        keyring_entry(service, &key)
            .unwrap()
            .delete_credential()
            .unwrap();
        assert_eq!(read, long);
        assert_eq!(short, "short");
        assert!(left.is_err());
    }

    fn source(server: &str, user: &str) -> SourceConfig {
        SourceConfig::new(SourceKind::Subsonic, server, user, false)
    }

    #[test]
    fn migrates_a_v1_config() {
        let v1 = br#"{"server":"https://music.example.com","user":"omar","api_key":false}"#;
        let config = SourcesConfig::from_json(v1).unwrap();
        assert_eq!(config.sources.len(), 1);
        assert_eq!(config.sources[0].server, "https://music.example.com");
        assert_eq!(config.sources[0].user, "omar");
        assert_eq!(config.active.as_ref(), Some(&config.sources[0].id));
    }

    #[test]
    fn round_trips_v2() {
        let one = source("https://a.example", "omar");
        let config = SourcesConfig {
            sources: vec![one.clone()],
            active: Some(one.id.clone()),
            ..Default::default()
        };
        let bytes = serde_json::to_vec(&config).unwrap();
        let back = SourcesConfig::from_json(&bytes).unwrap();
        assert_eq!(back, config);
    }

    #[test]
    fn a_damaged_file_keeps_its_readable_accounts_and_a_copy_of_itself() {
        let (a, b) = (source("https://a.example", "omar"), source("https://b.example", "omar"));
        let whole = SourcesConfig {
            sources: vec![a.clone(), b.clone()],
            active: Some(b.id.clone()),
            ..Default::default()
        };
        // An account of a kind this version doesn't know, and a file cut off part way.
        let mut unknown = serde_json::to_value(&whole).unwrap();
        unknown["sources"][0]["kind"] = "Future".into();
        let unknown = serde_json::to_vec(&unknown).unwrap();
        let cut = serde_json::to_vec(&whole).unwrap()[..40].to_vec();
        for (original, kept) in [(unknown, vec![b.clone()]), (cut, vec![])] {
            let root = std::env::temp_dir().join(format!("larplayer-config-{}", fastrand::u64(..)));
            let path = root.join("config.json");
            replace(&path, &original).unwrap();
            let mut config = SourcesConfig::load_from(&path).unwrap();
            assert_eq!(config.sources, kept);
            assert!(config.incomplete);
            assert_eq!(std::fs::read(&path).unwrap(), original, "reading leaves it alone");
            // Signing in again keeps the damaged file, once, and stores a whole one.
            config.upsert(a.clone());
            config.save_to(&path).unwrap();
            config.save_to(&path).unwrap();
            let copies: Vec<_> = root.read_dir().unwrap().flatten().map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|e| e == "bak"))
                .map(|path| std::fs::read(path).unwrap())
                .collect();
            assert_eq!(copies, [original]);
            let stored = SourcesConfig::load_from(&path).unwrap();
            assert_eq!(stored, config);
            assert!(stored.sources.contains(&a) && !stored.incomplete);
            std::fs::remove_dir_all(root).unwrap();
        }
        assert_eq!(SourcesConfig::load_from(std::path::Path::new("no-such-config.json")), None);
    }

    #[test]
    fn derived_ids_are_stable_and_identity_specific() {
        let a = SourceConfig::derive_id(SourceKind::Subsonic, "https://a.example", "omar");
        let b = SourceConfig::derive_id(SourceKind::Subsonic, "https://a.example", "omar");
        let other = SourceConfig::derive_id(SourceKind::Subsonic, "https://a.example", "someone");
        assert_eq!(a, b);
        assert_ne!(a, other);
        assert!(a.as_str().starts_with("subsonic-"));
    }

    #[test]
    fn upsert_does_not_duplicate_a_collision() {
        let a = source("https://a.example", "omar");
        let mut config = SourcesConfig {
            sources: vec![a.clone()],
            active: Some(a.id.clone()),
            ..Default::default()
        };
        let mut b = source("https://b.example", "omar");
        b.id = a.id.clone();
        config.upsert(b);
        assert_eq!(config.sources.len(), 2);
        assert_ne!(config.sources[0].id, config.sources[1].id);
    }

    #[test]
    fn signing_in_again_updates_the_same_source() {
        let first = source("https://a.example", "omar");
        let mut config = SourcesConfig {
            sources: vec![first.clone()],
            active: Some(first.id.clone()),
            ..Default::default()
        };
        let mut again = source("https://a.example", "omar");
        again.api_key = true;
        config.upsert(again);
        assert_eq!(config.sources.len(), 1);
        assert_eq!(config.sources[0].id, first.id);
        assert!(config.sources[0].api_key);
    }

    #[test]
    fn removing_the_active_source_picks_the_next() {
        let a = source("https://a.example", "omar");
        let b = source("https://b.example", "omar");
        let mut config = SourcesConfig {
            sources: vec![a.clone(), b.clone()],
            active: Some(a.id.clone()),
            ..Default::default()
        };
        config.remove(&a.id);
        assert_eq!(config.active, Some(b.id));
    }
}

/// Local shortcuts. Never persist a service's temporary artwork URL or token.
#[derive(Serialize, Deserialize)]
pub struct PlaylistPin {
    pub source: SourceId,
    pub id: String,
    pub name: String,
}

impl PlaylistPin {
    pub fn matches(&self, id: &crate::provider::PlaylistId) -> bool {
        &self.source == id.source() && self.id == id.as_str()
    }
}

/// Player settings kept between launches, as Lollypop keeps them in GSettings.
#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Slider position 0..1; the audio level is its cube (Lollypop's GStreamer CUBIC volume).
    pub volume: f32,
    pub repeat: crate::queue::Repeat,
    pub shuffle: crate::queue::Shuffle,
    /// Albums as a grid of covers (Lollypop's default) rather than a list beside the album.
    pub gallery: bool,
    /// Ask GitHub at startup whether there's a newer release.
    pub check_updates: bool,
    /// The sidebar lists Recently added (Navidrome and the local library).
    pub show_recently_added: bool,
    /// The sidebar names the Subsonic server, or which of several accounts with one service,
    /// rather than only the service.
    pub show_source_name: bool,
    /// A/B layout toggle for YouTube Music video results in Search: true = beside Songs
    /// in a second column (stacking below when narrow), false = always below Songs.
    pub search_videos_beside: bool,
    /// Where the server's music folder is on this PC, for the tag editor (e.g. `\\nas\music`).
    pub music_folder: String,
    /// Confirmed (local folder, server prefix) per Subsonic source.
    pub tag_folders: std::collections::HashMap<String, (String, String)>,
    /// UI font family: `DEFAULT_FONT` (bundled) for a fresh install, empty for the
    /// system's UI font.
    pub font: String,
    /// A .ttf/.otf/.ttc registered at launch, for a font that isn't installed.
    pub font_file: String,
    pub theme: Theme,
    #[serde(default)]
    pub default_look: DefaultLook,
    /// Use Ribbon or Aero caption buttons when their theme is selected.
    #[cfg(windows)]
    pub themed_window_controls: bool,
    pub xrb: XrbLook,
    pub aero: AeroLook,
    #[serde(default)]
    pub stereo98: Stereo98Look,
    #[serde(default)]
    pub particles: ParticlesLook,
    /// Slow the animations down while the window isn't the active one: the XRB wave and
    /// the bubbles hold still.
    pub pause_unfocused: bool,
    /// Keep drawing at the full rate while the window isn't the active one, rather than
    /// GPUI's 30 fps for an inactive window. Read when the window opens.
    pub full_rate_unfocused: bool,
    /// Look up lyrics on LRCLIB when the song's own source has none. Sends the song's
    /// artist, title, album and length there.
    pub lyrics_online: bool,
    /// Show the song on Discord ("Listening to ...") while it plays.
    pub discord: bool,
    /// Show the service name next to the artist on Discord.
    pub discord_show_source: bool,
    /// Show a distinct album title above the artist on Discord.
    pub discord_show_album: bool,
    /// Another Discord application to show as; empty is LARPlayer's own.
    pub discord_app_id: String,
    /// Find covers for songs without a public one (local files, your own server) on iTunes,
    /// so Discord can show them. Sends the artist and album to Apple, so it's opt-in.
    pub discord_covers: bool,
    /// Show Discord your own server's public cover links. They carry the server's address, so
    /// it's opt-in; a streaming service's covers are public already and always show.
    pub discord_source_covers: bool,
    /// ListenBrainz and Last.fm (BYOK) scrobbling preferences.
    #[serde(default)]
    pub scrobble: ScrobbleSettings,
    /// The tab Now Playing shows beside the song, as last left.
    pub now_playing_tab: NowPlayingTab,
    /// How wide Now Playing's song column is beside the lyrics, in pixels.
    pub now_playing_split: f32,
    /// The sidebar: full or folded to a rail of icons.
    pub sidebar: SidebarMode,
    /// The full sidebar's width, in pixels.
    pub sidebar_width: f32,
    pub playlist_pins: Vec<PlaylistPin>,
    /// Keyboard shortcuts the user changed, by shortcut id: the keystroke (as GPUI spells
    /// it, `ctrl-b`), or empty for none. The rest keep their defaults.
    pub shortcuts: std::collections::BTreeMap<String, String>,
}

/// ListenBrainz (or compatible self-hosted server like Maloja / Koito) scrobbling settings.
/// The user token itself lives in the OS credential store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListenBrainzSettings {
    pub enabled: bool,
    pub url: String,
    pub username: String,
}

impl Default for ListenBrainzSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            url: "https://api.listenbrainz.org".into(),
            username: String::new(),
        }
    }
}

/// Last.fm (Bring Your Own Key) scrobbling settings.
/// Both the shared secret and the session key live in the OS credential store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastFmSettings {
    pub enabled: bool,
    pub username: String,
    pub api_key: String,
    /// Sync loved/unloved tracks to Last.fm when starring songs.
    pub love_sync: bool,
}

impl Default for LastFmSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            username: String::new(),
            api_key: String::new(),
            love_sync: true,
        }
    }
}

/// Shared scrobbling settings across ListenBrainz and Last.fm.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrobbleSettings {
    pub listenbrainz: ListenBrainzSettings,
    pub lastfm: LastFmSettings,
    /// Sources explicitly excluded from external scrobbling (all sources are enabled by default).
    pub excluded_sources: Vec<SourceId>,
}

impl ScrobbleSettings {
    pub fn allows_source(&self, source: &SourceId) -> bool {
        !self.excluded_sources.contains(source)
    }

    pub fn any_enabled(&self) -> bool {
        self.listenbrainz.enabled || self.lastfm.enabled
    }
}

/// The Aero backdrop's look. Hues and the light are slider positions 0..1.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AeroLook {
    pub style: AeroStyle,
    /// The backdrop's hue.
    pub back_hue: f32,
    /// The hue of the light streaks and sheets.
    pub streak_hue: f32,
    /// How strong the light curtains (Aurora) or sun rays (Skyline) are.
    pub rays: f32,
    /// The backdrop takes the album's hue, the streaks its complement; the hue sliders
    /// are off.
    pub album: bool,
    /// The backdrop and streak colours change places.
    pub swap: bool,
    /// Soap bubbles drifting over it.
    pub bubbles: bool,
    /// The bubbles move at the display's refresh rate rather than 45 fps.
    pub full_rate: bool,
    /// The bubbles are LiquidGlass panels, drawn by that library's own shaders (Windows).
    pub glass: bool,
    /// Bubbles passing over album covers bend them through their rims, as they bend the
    /// wallpaper. A few percent of GPU while bubbles cross covers.
    pub bend_covers: bool,
}

/// Which Aero wallpaper.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum AeroStyle {
    /// Teal aurora curtains, a sweeping sheet of light, a glow at the bottom.
    #[default]
    #[serde(alias = "Vista")]
    Aurora,
    /// Clear blue sky, a bright glow low on the right, a few fine light lines.
    #[serde(alias = "Seven")]
    Skyline,
}

impl AeroStyle {
    /// The hues it's drawn in by default: backdrop, streaks.
    pub fn hues(self) -> (f32, f32) {
        match self {
            AeroStyle::Aurora => (0.48, 0.2),
            AeroStyle::Skyline => (0.6, 0.3),
        }
    }
}

impl Default for AeroLook {
    fn default() -> Self {
        let (back_hue, streak_hue) = AeroStyle::Aurora.hues();
        Self { style: AeroStyle::Aurora, back_hue, streak_hue, rays: 0.5, album: false, swap: false, bubbles: true, full_rate: false, glass: true, bend_covers: true }
    }
}

/// Which wave style the Ribbon (XRB) theme renders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum XrbStyle {
    #[default]
    Ribbon,
    Classic,
}

impl XrbStyle {
    /// Keep the saved choice when opening settings in a build without Classic.
    pub fn is_classic(self) -> bool {
        !cfg!(target_os = "macos") && self == Self::Classic
    }
}

/// The XRB wave's look, as slider positions 0..1.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XrbLook {
    /// Which wave style to render (Ribbon or experimental Classic when enabled).
    pub style: XrbStyle,
    /// How strongly the folds light up against the rest of the sheet.
    pub glow: f32,
    /// How tall the sheet fans out.
    pub height: f32,
    /// Wash the colour's analogous colours over the gradient (the album's, the user's own or
    /// the month's), as the Default theme does.
    pub harmony: bool,
    /// Use the display's refresh rate above the usual cap (60 fps on macOS, 45 elsewhere).
    pub full_rate: bool,
    /// How many sparkles drift over the sheet, and how bright (0: none).
    pub sparkles: f32,
    /// How fast the wave and sparkles move.
    pub speed: f32,
    /// How choppy the sheet is: a smooth swell to more folds.
    pub ripple: f32,
    /// How strongly the sheet shows against the background.
    pub intensity: f32,
    /// How high or low the sheet sits.
    pub position: f32,
    /// Where the background's colour comes from.
    pub colour: XrbColour,
    /// The background's hue with `colour` set to a hue of its own.
    pub hue: f32,
    /// The sidebar's icons, arrows and hearts in flat white, not the player buttons' greys.
    pub flat_icons: bool,
}

/// How the sidebar shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidebarMode {
    #[default]
    Full,
    #[serde(alias = "Hidden")]
    Rail,
}

/// What Now Playing shows beside the song.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NowPlayingTab {
    UpNext,
    #[default]
    Lyrics,
    Visualizer,
}

/// Where the XRB's colour comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum XrbColour {
    /// The album open or playing.
    #[default]
    Album,
    /// A hue of the user's.
    Hue,
    /// A colour for each month.
    Monthly,
}

impl Default for XrbLook {
    fn default() -> Self {
        Self {
            style: XrbStyle::Ribbon,
            glow: 0.3,
            height: 0.6,
            harmony: false,
            full_rate: false,
            sparkles: 0.5,
            speed: 0.5,
            ripple: 0.5,
            intensity: 0.5,
            position: 0.5,
            colour: XrbColour::Album,
            hue: 0.62,
            flat_icons: false,
        }
    }
}

/// Shape preset for the 120k GPU particle visualizer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ParticleShape {
    #[default]
    Galaxy,
    Nebula,
    Wave,
    Sphere,
}

impl ParticleShape {
    pub const ALL: [Self; 4] = [Self::Galaxy, Self::Nebula, Self::Wave, Self::Sphere];

    pub fn label(self) -> &'static str {
        match self {
            Self::Galaxy => "Galaxy",
            Self::Nebula => "Nebula",
            Self::Wave => "Wave",
            Self::Sphere => "Sphere",
        }
    }

    pub fn as_u32(self) -> u32 {
        match self {
            Self::Galaxy => 0,
            Self::Nebula => 1,
            Self::Wave => 2,
            Self::Sphere => 3,
        }
    }
}

/// Appearance and motion settings for the 120k GPU particle visualizer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParticlesLook {
    pub shape: ParticleShape,
    pub hue: f32,
    pub album_hue: bool,
    pub flow: f32,
    pub size: f32,
    pub high_count: bool,
    pub full_rate: bool,
    pub pause_unfocused: bool,
    pub full_rate_unfocused: bool,
}

impl Default for ParticlesLook {
    fn default() -> Self {
        Self {
            shape: ParticleShape::Galaxy,
            hue: 195.0 / 360.0,
            album_hue: true,
            flow: 0.45,
            size: 0.365,
            high_count: true,
            full_rate: false,
            pause_unfocused: true,
            full_rate_unfocused: false,
        }
    }
}

/// Appearance of the Default theme's backdrop and UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DefaultTone {
    /// Adapts to the album cover (or custom hue when unlocked).
    #[default]
    Adaptive,
    /// Fixed neutral dark grey, ignoring album colours.
    Dark,
    /// Fixed neutral light grey, ignoring album colours.
    Light,
}

/// The Default theme's look.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultLook {
    /// Adaptive colours, or fixed neutral Dark / Light grey.
    pub tone: DefaultTone,
    /// When `true`, Adaptive follows the album's colours; when `false`, uses `hue`.
    pub adaptive_colour: bool,
    /// Custom hue (0..1) used when `tone == Adaptive && !adaptive_colour`.
    pub hue: f32,
}

impl Default for DefaultLook {
    fn default() -> Self {
        Self {
            tone: DefaultTone::Adaptive,
            adaptive_colour: true,
            hue: 0.62,
        }
    }
}

/// The Stereo 98 theme's look.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stereo98Look {
    /// Adapt the title bar, active highlights and VFD LED display to the album cover's colour.
    /// When false, uses classic Windows 98 navy (#000080) and ice-blue LEDs.
    pub adaptive_colour: bool,
}

impl Default for Stereo98Look {
    fn default() -> Self {
        Self { adaptive_colour: true }
    }
}

/// What the window is painted with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Theme {
    /// Default theme: adaptive album/custom washes, or static Dark/Light grey.
    #[default]
    #[serde(alias = "Default")]
    Album,
    /// The ribbon: a wave inspired by the PS3's XMB, in the album's hue.
    #[serde(alias = "Xmb")]
    Xrb,
    /// Frutiger Aero: an aurora wallpaper, and bubbles.
    Aero,
    /// Classic Windows 98 hi-fi stereo deck interface.
    Stereo98,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: 1.0,
            repeat: Default::default(),
            shuffle: Default::default(),
            gallery: true,
            check_updates: true,
            show_recently_added: true,
            show_source_name: false,
            search_videos_beside: true,
            music_folder: String::new(),
            tag_folders: Default::default(),
            // Fresh installs only: a settings file that has the field keeps its font.
            font: crate::ui::DEFAULT_FONT.into(),
            font_file: String::new(),
            theme: Theme::Album,
            default_look: DefaultLook::default(),
            #[cfg(windows)]
            themed_window_controls: true,
            xrb: XrbLook::default(),
            aero: AeroLook::default(),
            stereo98: Stereo98Look::default(),
            particles: ParticlesLook::default(),
            pause_unfocused: true,
            full_rate_unfocused: false,
            lyrics_online: true,
            discord: true,
            discord_show_source: false,
            discord_show_album: false,
            discord_app_id: String::new(),
            discord_covers: false,
            discord_source_covers: false,
            scrobble: ScrobbleSettings::default(),
            now_playing_tab: NowPlayingTab::Lyrics,
            now_playing_split: 420.,
            sidebar: SidebarMode::Full,
            sidebar_width: 200.,
            playlist_pins: Vec::new(),
            shortcuts: Default::default(),
        }
    }
}

pub(crate) fn replace(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", fastrand::u64(..)));
    let write_result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows::Win32::Storage::FileSystem::{
                MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            };
            use windows::core::PCWSTR;
            let from: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
            let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            // SAFETY: both paths are NUL-terminated UTF-16 strings; the temporary is in the
            // destination directory, so replacement stays on the same volume.
            unsafe {
                MoveFileExW(
                    PCWSTR(from.as_ptr()),
                    PCWSTR(to.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
            .map_err(std::io::Error::from)?;
        }
        #[cfg(not(windows))]
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        std::fs::remove_file(tmp).ok();
        return Err(error.into());
    }
    Ok(())
}

impl Settings {
    pub fn load() -> Self {
        Self::load_from(&dir().join("settings.json"))
    }

    fn load_from(path: &std::path::Path) -> Self {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let first = Self { theme: [Theme::Album, Theme::Xrb, Theme::Aero][fastrand::usize(..3)], ..Self::default() };
                let _ = first.save_to(path);
                return first;
            }
            Err(error) => {
                eprintln!("Cannot read settings: {error}");
                return Self::offline_defaults();
            }
        };
        if let Ok(mut fields) = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes) {
            // The ribbon's look was filed under `xmb` up to 0.1.3.
            if let Some(look) = fields.remove("xmb") {
                fields.entry("xrb").or_insert(look);
            }
            if let Ok(settings) = serde_json::from_value(fields.clone().into()) {
                return settings;
            }
            // Decode each field independently so a new enum variant cannot reset unrelated choices.
            fields.retain(|key, value| {
                serde_json::from_value::<Self>(serde_json::json!({ (key): value })).is_ok()
            });
            for key in ["discord", "lyrics_online"] {
                fields.entry(key).or_insert(false.into());
            }
            if let Ok(settings) = serde_json::from_value(serde_json::Value::Object(fields)) {
                return settings;
            }
        }
        Self::offline_defaults()
    }

    fn offline_defaults() -> Self {
        Self { discord: false, lyrics_online: false, ..Self::default() }
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&dir().join("settings.json"))
    }

    fn save_to(&self, path: &std::path::Path) -> Result<()> {
        let mut updated = serde_json::to_value(self)?;
        match std::fs::read(path) {
            Ok(old) => {
                if serde_json::from_slice::<Self>(&old).is_err() {
                    // Preserve the original before the first explicit edit after recovery.
                    let backup = path.with_extension(format!("{}.bak", fastrand::u64(..)));
                    replace(&backup, &old)?;
                }
                if let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_slice(&old) {
                    fields.remove("xmb");
                    fields.extend(updated.as_object_mut().unwrap().clone());
                    updated = serde_json::Value::Object(fields);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        replace(path, &serde_json::to_vec_pretty(&updated)?)
    }
}

#[test]
fn settings_recover_independent_fields_without_overwriting_the_original() {
    let root = std::env::temp_dir().join(format!("larplayer-settings-{}", fastrand::u64(..)));
    let path = root.join("settings.json");
    let original = br#"{"volume":0.27,"sidebar":"Future","discord":false,"lyrics_online":false,"future":42}"#;
    replace(&path, original).unwrap();
    let mut settings = Settings::load_from(&path);
    assert_eq!(settings.volume, 0.27);
    assert!(!settings.discord && !settings.lyrics_online);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    settings.volume = 0.42;
    settings.save_to(&path).unwrap();
    assert_eq!(Settings::load_from(&path).volume, 0.42);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["future"], 42);
    assert!(root.read_dir().unwrap().flatten().any(|entry| std::fs::read(entry.path()).unwrap() == original));
    replace(&path, b"{").unwrap();
    let broken = Settings::load_from(&path);
    assert!(!broken.discord && !broken.lyrics_online);
    assert_eq!(std::fs::read(&path).unwrap(), b"{");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn settings_from_before_the_ribbon_was_renamed_still_load() {
    let root = std::env::temp_dir().join(format!("larplayer-settings-{}", fastrand::u64(..)));
    let path = root.join("settings.json");
    replace(&path, br#"{"theme":"Xmb","xmb":{"glow":0.9,"colour":"Monthly"},"aero":{"style":"Seven"}}"#).unwrap();
    let settings = Settings::load_from(&path);
    assert_eq!((settings.theme, settings.xrb.glow), (Theme::Xrb, 0.9));
    assert_eq!((settings.xrb.colour, settings.aero.style), (XrbColour::Monthly, AeroStyle::Skyline));
    settings.save_to(&path).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("mb\"") && !saved.contains("Seven"), "saved under the new names: {saved}");
    // An older LARPlayer sharing the folder writes its own name back beside the new one.
    replace(&path, saved.replacen('{', r#"{"xmb":{"glow":0.1},"#, 1).as_bytes()).unwrap();
    let both = Settings::load_from(&path);
    assert_eq!((both.theme, both.xrb.glow), (Theme::Xrb, 0.9));
    std::fs::remove_dir_all(root).unwrap();
}

/// "music.example.com/" -> "https://music.example.com"
pub fn normalize_server(server: &str) -> String {
    let server = server.trim().trim_end_matches('/');
    if server.contains("://") {
        server.to_string()
    } else {
        format!("https://{server}")
    }
}

/// `LARPLAYER_CONFIG_DIR` points a second copy (a test, a portable install) at its own
/// settings, so it can't overwrite the main one's.
pub(crate) fn dir() -> PathBuf {
    match std::env::var_os("LARPLAYER_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            // The settings and sign-ins kept under the app's old name move over
            // on first use; if they can't (a file held open), the old folder stays in use.
            static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
            DIR.get_or_init(|| {
                let base = dirs::config_dir().unwrap_or_default();
                let (dir, old) = (base.join("LARPlayer"), base.join(OLD_NAME));
                if !dir.exists() && old.is_dir() && std::fs::rename(&old, &dir).is_err() {
                    return old;
                }
                dir
            })
            .clone()
        }
    }
}

fn path() -> PathBuf {
    dir().join("config.json")
}

// SPDX-License-Identifier: Apache-2.0
//! Where `krishiv login` keeps a platform token and where every platform command finds it.
//!
//! Order: `KRISHIV_TOKEN` (with `KRISHIV_HOST`) signs a CI job in with no file; otherwise the
//! token of the profile is read from the credentials file, `~/.krishiv/credentials.json`
//! (`KRISHIV_CREDENTIALS` moves it). On Unix the file is mode 0600 in a 0700 folder, and a
//! credentials file readable by others is refused with the `chmod` to run. On Windows the file has no
//! access list of its own: it is protected only by the default access of the user's profile folder
//! (`%USERPROFILE%`), which is where it lives unless `KRISHIV_CREDENTIALS` moves it. The file is never
//! chosen silently: `login` announces it on stderr. `KRISHIV_TOKEN_STORAGE=keychain` asks for the
//! operating system's key store, which this build does not have yet: that is an error, never a quiet
//! fall back to the file.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// A token and the platform it was issued by. Its `Debug` leaves the token out.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct StoredToken {
    /// The platform's address, e.g. `https://krishiv.example.com`.
    pub(crate) host: String,
    /// The opaque CLI token (`kcli_...`).
    pub(crate) token: String,
    /// When the token stops working, RFC 3339 UTC, if the server said.
    pub(crate) expires_at: Option<String>,
}

impl std::fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredToken")
            .field("host", &self.host)
            .field("token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Where a token was found, for `whoami --show-source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TokenSource {
    /// `KRISHIV_TOKEN` and `KRISHIV_HOST`.
    Environment,
    /// The credentials file at this path.
    File(PathBuf),
}

/// A failure to read or write the stored token.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    /// The credentials file could be read by others (checked on Unix only).
    #[cfg(unix)]
    #[error(
        "{path} can be read by other users; run `chmod 600 {path}` and try again",
        path = .0.display()
    )]
    Permissions(PathBuf),
    /// Reading or writing the file failed.
    #[error("{path}: {err}", path = .0.display(), err = .1)]
    Io(PathBuf, #[source] std::io::Error),
    /// A newer `krishiv` wrote the file in a layout this one does not know.
    #[error(
        "{path} was written by a newer krishiv (credentials file version {version}); use that version, or move the file away",
        path = .0.display(), version = .1
    )]
    Newer(PathBuf, u64),
    /// The file is not the JSON this CLI writes.
    #[error("{path} is not a credentials file: {reason}", path = .0.display(), reason = .1)]
    Malformed(PathBuf, String),
    /// `KRISHIV_TOKEN_STORAGE` named a store this build cannot use.
    #[error(
        "KRISHIV_TOKEN_STORAGE={0}: this build keeps tokens only in a file; unset it or set it to `file`"
    )]
    Storage(String),
    /// `KRISHIV_TOKEN` was set without `KRISHIV_HOST`.
    #[error("KRISHIV_TOKEN is set but KRISHIV_HOST is not; set both")]
    HostMissing,
    /// No home directory to put `~/.krishiv` in.
    #[error("no home directory; set KRISHIV_CREDENTIALS to the credentials file to use")]
    NoHome,
}

/// The environment the store reads, passed in so tests do not touch the process environment. Its `Debug`
/// leaves `KRISHIV_TOKEN` out.
#[derive(Clone, Default)]
pub(crate) struct StoreEnv {
    /// `KRISHIV_TOKEN`.
    pub(crate) token: Option<String>,
    /// `KRISHIV_HOST`.
    pub(crate) host: Option<String>,
    /// `KRISHIV_TOKEN_STORAGE`.
    pub(crate) storage: Option<String>,
    /// `KRISHIV_CREDENTIALS`.
    pub(crate) credentials: Option<PathBuf>,
    /// `HOME`.
    pub(crate) home: Option<PathBuf>,
}

impl std::fmt::Debug for StoreEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreEnv")
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("host", &self.host)
            .field("storage", &self.storage)
            .field("credentials", &self.credentials)
            .field("home", &self.home)
            .finish()
    }
}

impl StoreEnv {
    /// The process environment.
    pub(crate) fn from_process() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        Self {
            token: var("KRISHIV_TOKEN"),
            host: var("KRISHIV_HOST"),
            storage: var("KRISHIV_TOKEN_STORAGE"),
            credentials: var("KRISHIV_CREDENTIALS").map(PathBuf::from),
            // Windows sets USERPROFILE, not HOME.
            home: home_from(|name| std::env::var_os(name)),
        }
    }

    /// The credentials file, after checking `KRISHIV_TOKEN_STORAGE` allows a file.
    pub(crate) fn credentials_path(&self) -> Result<PathBuf, StoreError> {
        match self.storage.as_deref() {
            None | Some("file") => {}
            Some(other) => return Err(StoreError::Storage(other.to_owned())),
        }
        if let Some(path) = &self.credentials {
            return Ok(path.clone());
        }
        self.home
            .as_ref()
            .map(|home| home.join(".krishiv").join("credentials.json"))
            .ok_or(StoreError::NoHome)
    }

    /// The token for `profile`: the environment's, else the file's; `None` when signed out.
    pub(crate) fn load(
        &self,
        profile: &str,
    ) -> Result<Option<(StoredToken, TokenSource)>, StoreError> {
        if let Some(token) = &self.token {
            let host = self.host.clone().ok_or(StoreError::HostMissing)?;
            let stored = StoredToken {
                host,
                token: token.clone(),
                expires_at: None,
            };
            return Ok(Some((stored, TokenSource::Environment)));
        }
        let path = self.credentials_path()?;
        let mut all = read_file(&path)?;
        Ok(all.remove(profile).map(|t| (t, TokenSource::File(path))))
    }

    /// Every stored profile; the environment's token is not one.
    pub(crate) fn profiles(&self) -> Result<BTreeMap<String, StoredToken>, StoreError> {
        read_file(&self.credentials_path()?)
    }

    /// Checks, before a token is issued, that `save` can work: the storage is a file, the file (if any) is
    /// readable, private and of a known version, and its folder can be written. Returns the path.
    pub(crate) fn prepare(&self) -> Result<PathBuf, StoreError> {
        let path = self.credentials_path()?;
        read_file(&path)?;
        let io = |e| StoreError::Io(path.clone(), e);
        if let Some(dir) = path.parent() {
            create_private_dir(dir).map_err(io)?;
        }
        let probe = temp_path(&path);
        open_private(&probe).map_err(io)?;
        fs::remove_file(&probe).map_err(io)?;
        Ok(path)
    }

    /// Store `token` for `profile`, creating the file with mode 0600; returns the path written.
    pub(crate) fn save(&self, profile: &str, token: StoredToken) -> Result<PathBuf, StoreError> {
        let path = self.credentials_path()?;
        let _lock = lock(&path)?;
        let mut all = read_file(&path)?;
        all.insert(profile.to_owned(), token);
        write_file(&path, &all)?;
        Ok(path)
    }

    /// Forget the token of `profile`; returns the one removed, if there was one.
    pub(crate) fn remove(&self, profile: &str) -> Result<Option<StoredToken>, StoreError> {
        let path = self.credentials_path()?;
        let _lock = lock(&path)?;
        let mut all = read_file(&path)?;
        let removed = all.remove(profile);
        if removed.is_some() {
            write_file(&path, &all)?;
        }
        Ok(removed)
    }
}

fn read_file(path: &Path) -> Result<BTreeMap<String, StoredToken>, StoreError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(StoreError::Io(path.to_owned(), e)),
    };
    check_private(path)?;
    let malformed = |reason: &str| StoreError::Malformed(path.to_owned(), reason.to_owned());
    let doc: Value = serde_json::from_str(&text).map_err(|e| malformed(&e.to_string()))?;
    // A missing version is version 1; a later one is refused, so its profiles are never rewritten away.
    match doc.get("version") {
        None => {}
        Some(v) => match v.as_u64() {
            Some(1) => {}
            Some(n) if n > 1 => return Err(StoreError::Newer(path.to_owned(), n)),
            _ => return Err(malformed("`version` is not 1")),
        },
    }
    let profiles = doc
        .get("profiles")
        .and_then(Value::as_object)
        .ok_or_else(|| malformed("no `profiles` object"))?;
    let mut out = BTreeMap::new();
    for (name, entry) in profiles {
        let field = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
        let (Some(host), Some(token)) = (field("host"), field("token")) else {
            return Err(malformed(&format!("profile `{name}` has no host or token")));
        };
        out.insert(
            name.clone(),
            StoredToken {
                host,
                token,
                expires_at: field("expires_at"),
            },
        );
    }
    Ok(out)
}

fn write_file(path: &Path, all: &BTreeMap<String, StoredToken>) -> Result<(), StoreError> {
    let io = |e| StoreError::Io(path.to_owned(), e);
    let mut profiles = Map::new();
    for (name, t) in all {
        let mut entry = Map::new();
        entry.insert("host".into(), Value::String(t.host.clone()));
        entry.insert("token".into(), Value::String(t.token.clone()));
        if let Some(at) = &t.expires_at {
            entry.insert("expires_at".into(), Value::String(at.clone()));
        }
        profiles.insert(name.clone(), Value::Object(entry));
    }
    let mut doc = Map::new();
    doc.insert("version".into(), Value::from(1));
    doc.insert("profiles".into(), Value::Object(profiles));
    let text = serde_json::to_string_pretty(&Value::Object(doc))
        .map_err(|e| StoreError::Malformed(path.to_owned(), e.to_string()))?;
    if let Some(dir) = path.parent() {
        create_private_dir(dir).map_err(io)?;
    }
    // Write a private sibling first and rename it over, so the token is never readable by others
    // and a crash leaves the old file whole.
    let tmp = temp_path(path);
    let mut file = open_private(&tmp).map_err(io)?;
    file.write_all(text.as_bytes()).map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    fs::rename(&tmp, path).map_err(io)
}

/// The home folder: `HOME`, else `USERPROFILE` (Windows sets that, not `HOME`).
fn home_from(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| var(name).filter(|h| !h.is_empty()))
        .map(PathBuf::from)
}

/// Holds `<path>.lock` exclusively while a command reads, changes and writes the file, so two commands at
/// once never lose each other's profile. The lock ends when the returned file is dropped.
fn lock(path: &Path) -> Result<fs::File, StoreError> {
    let io = |e| StoreError::Io(path.to_owned(), e);
    if let Some(dir) = path.parent() {
        create_private_dir(dir).map_err(io)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path.with_file_name(name)).map_err(io)?;
    file.lock().map_err(io)?;
    Ok(file)
}

/// A sibling of `path` private to this process, so two commands writing at once never share it.
fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    path.with_file_name(name)
}

/// Creates the folder of the credentials file; one this creates is readable by its owner only (0700).
#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    if dir.is_dir() {
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let _ = fs::remove_file(path);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

#[cfg(unix)]
fn check_private(path: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt as _;
    let meta = fs::metadata(path).map_err(|e| StoreError::Io(path.to_owned(), e))?;
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(StoreError::Permissions(path.to_owned()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private(_path: &Path) -> Result<(), StoreError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(dir: &Path) -> StoreEnv {
        StoreEnv {
            home: Some(dir.to_owned()),
            ..StoreEnv::default()
        }
    }

    fn token(t: &str) -> StoredToken {
        StoredToken {
            host: "https://p.example".into(),
            token: t.into(),
            expires_at: Some("2027-03-09T00:00:00Z".into()),
        }
    }

    #[test]
    fn save_load_remove_round_trip_per_profile() -> Result<(), StoreError> {
        let dir = tempfile::tempdir().map_err(|e| StoreError::Io(PathBuf::new(), e))?;
        let env = env(dir.path());
        assert_eq!(env.load("default")?, None);
        let path = env.save("default", token("kcli_a"))?;
        env.save("other", token("kcli_b"))?;
        assert_eq!(path, dir.path().join(".krishiv/credentials.json"));
        let (got, source) = env.load("default")?.ok_or(StoreError::NoHome)?;
        assert_eq!(got, token("kcli_a"));
        assert_eq!(source, TokenSource::File(path));
        assert_eq!(env.remove("default")?, Some(token("kcli_a")));
        assert_eq!(env.load("default")?, None);
        assert_eq!(env.load("other")?.map(|(t, _)| t), Some(token("kcli_b")));
        assert_eq!(env.remove("default")?, None);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private_and_a_readable_one_is_refused() -> Result<(), StoreError> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().map_err(|e| StoreError::Io(PathBuf::new(), e))?;
        let env = env(dir.path());
        let path = env.save("default", token("kcli_a"))?;
        let io = |e| StoreError::Io(path.clone(), e);
        assert_eq!(
            fs::metadata(&path).map_err(io)?.permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).map_err(io)?;
        let err = env
            .load("default")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("chmod 600"), "{err}");
        Ok(())
    }

    #[test]
    fn environment_token_wins_and_needs_a_host() -> Result<(), StoreError> {
        let dir = tempfile::tempdir().map_err(|e| StoreError::Io(PathBuf::new(), e))?;
        let mut env = env(dir.path());
        env.save("default", token("kcli_file"))?;
        env.token = Some("kcli_env".into());
        assert!(matches!(env.load("default"), Err(StoreError::HostMissing)));
        env.host = Some("https://ci.example".into());
        let (got, source) = env.load("default")?.ok_or(StoreError::NoHome)?;
        assert_eq!(
            (got.token.as_str(), got.host.as_str()),
            ("kcli_env", "https://ci.example")
        );
        assert_eq!(source, TokenSource::Environment);
        Ok(())
    }

    #[test]
    fn keychain_storage_is_an_error_not_a_silent_file() {
        let env = StoreEnv {
            storage: Some("keychain".into()),
            ..StoreEnv::default()
        };
        assert!(matches!(env.credentials_path(), Err(StoreError::Storage(s)) if s == "keychain"));
    }

    #[test]
    fn malformed_file_names_the_problem() -> Result<(), StoreError> {
        let dir = tempfile::tempdir().map_err(|e| StoreError::Io(PathBuf::new(), e))?;
        let env = env(dir.path());
        let path = env.save("default", token("kcli_a"))?;
        fs::write(&path, "{\"profiles\": {\"default\": {}}}")
            .map_err(|e| StoreError::Io(path, e))?;
        let err = env
            .load("default")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("has no host or token"), "{err}");
        Ok(())
    }

    #[test]
    fn a_newer_file_is_refused_and_left_alone() -> Result<(), StoreError> {
        let dir = tempfile::tempdir().map_err(|e| StoreError::Io(PathBuf::new(), e))?;
        let env = env(dir.path());
        let path = env.save("default", token("kcli_a"))?;
        let newer = "{\"version\": 2, \"profiles\": {}, \"keyring\": {}}";
        fs::write(&path, newer).map_err(|e| StoreError::Io(path.clone(), e))?;
        assert!(matches!(env.load("default"), Err(StoreError::Newer(_, 2))));
        assert!(matches!(
            env.save("default", token("kcli_b")),
            Err(StoreError::Newer(_, 2))
        ));
        assert!(matches!(env.prepare(), Err(StoreError::Newer(_, 2))));
        let kept = fs::read_to_string(&path).map_err(|e| StoreError::Io(path.clone(), e))?;
        assert_eq!(kept, newer);
        // No version at all is version 1.
        fs::write(&path, "{\"profiles\": {}}").map_err(|e| StoreError::Io(path.clone(), e))?;
        assert_eq!(env.load("default")?, None);
        Ok(())
    }

    #[test]
    fn prepare_checks_the_store_without_writing_a_token() -> Result<(), StoreError> {
        let dir = tempfile::tempdir().map_err(|e| StoreError::Io(PathBuf::new(), e))?;
        let env = env(dir.path());
        let path = env.prepare()?;
        assert_eq!(path, dir.path().join(".krishiv/credentials.json"));
        assert!(!path.exists());
        let leftovers = fs::read_dir(dir.path().join(".krishiv"))
            .map_err(|e| StoreError::Io(path.clone(), e))?
            .count();
        assert_eq!(leftovers, 0);
        assert!(matches!(
            StoreEnv::default().prepare(),
            Err(StoreError::NoHome)
        ));
        let keychain = StoreEnv {
            storage: Some("keychain".into()),
            ..env.clone()
        };
        assert!(matches!(keychain.prepare(), Err(StoreError::Storage(_))));
        Ok(())
    }

    #[test]
    fn debug_never_shows_a_token() {
        let env = StoreEnv {
            token: Some("kcli_secret".into()),
            ..StoreEnv::default()
        };
        let text = format!("{env:?} {:?}", token("kcli_secret"));
        assert!(!text.contains("kcli_secret"), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
    }

    #[test]
    fn home_falls_back_to_userprofile() {
        let vars = |set: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                set.iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| std::ffi::OsString::from(v))
            }
        };
        assert_eq!(
            home_from(vars(&[("HOME", "/h"), ("USERPROFILE", "C:\\u")])),
            Some(PathBuf::from("/h"))
        );
        assert_eq!(
            home_from(vars(&[("USERPROFILE", "C:\\u")])),
            Some(PathBuf::from("C:\\u"))
        );
        assert_eq!(
            home_from(vars(&[("HOME", ""), ("USERPROFILE", "C:\\u")])),
            Some(PathBuf::from("C:\\u"))
        );
        assert_eq!(home_from(vars(&[])), None);
    }

    #[test]
    fn concurrent_writers_keep_every_profile() -> Result<(), StoreError> {
        let dir = tempfile::tempdir().map_err(|e| StoreError::Io(PathBuf::new(), e))?;
        let env = env(dir.path());
        std::thread::scope(|s| {
            for i in 0..8 {
                let env = env.clone();
                s.spawn(move || env.save(&format!("p{i}"), token(&format!("kcli_{i}"))));
            }
        });
        for i in 0..8 {
            assert_eq!(
                env.load(&format!("p{i}"))?.map(|(t, _)| t.token),
                Some(format!("kcli_{i}"))
            );
        }
        Ok(())
    }
}

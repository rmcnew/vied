//! Project trust (design §17.1, D29, plan M5.1).
//!
//! Language servers can run a project's code when they start, and a project's
//! `.guru/config.toml` can set commands, so guru asks once per project root before either is
//! used. The decision is kept between sessions in the state file: a record names the
//! environment and the root (as a `file:` URI, which keeps any path's bytes), the decision,
//! when it was made, and for a trusted project the BLAKE3 hash of the configuration file the
//! user approved. A record covers its root and everything under it; the record of the nearest
//! root wins.
//!
//! Instances of guru that run at the same time merge their records when they save the state
//! file, the newer decision for each root winning. `:Trust revoke` writes a revoked record
//! instead of removing the record, so that another instance's older copy cannot bring the
//! trust back.

use serde::{Deserialize, Serialize};

use crate::core::location::{EnvId, EnvPath};
use crate::core::lsp::uri::{path_to_uri, uri_to_path};

/// What the user decided about a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrustDecision {
    /// Language servers start, and the approved project configuration applies.
    Trusted,
    /// Nothing from the project runs, and guru does not ask again.
    #[default]
    Untrusted,
    /// The decision was taken back (`:Trust revoke`): guru asks again.
    Revoked,
}

/// One trust decision, as the state file keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SavedTrust {
    /// The environment, as its name (`local`).
    pub env: String,
    /// The project root, as a `file:` URI.
    pub root: String,
    /// The decision.
    pub decision: TrustDecision,
    /// The BLAKE3 hash (hex) of the `.guru/config.toml` the user approved, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_hash: Option<String>,
    /// When the decision was made, in seconds since the Unix epoch.
    pub time: u64,
}

impl SavedTrust {
    /// The root as a path, if the record's URI names one.
    #[must_use]
    pub fn root_path(&self) -> Option<EnvPath> {
        uri_to_path(&self.root.parse().ok()?)
    }
}

/// A project configuration file (`.guru/config.toml`) as read, for the trust prompt and, once
/// approved, for the configuration (design §17.1, G21).
#[derive(Clone, PartialEq, Eq)]
pub struct ProjectConfigFile {
    /// The project root: the directory that holds `.guru/`.
    pub root: EnvPath,
    /// The file.
    pub path: EnvPath,
    /// Its contents.
    pub text: String,
    /// Its BLAKE3 hash, in hex.
    pub hash: String,
    /// The commands it configures, as the trust prompt lists them.
    pub commands: Vec<String>,
}

impl std::fmt::Debug for ProjectConfigFile {
    /// Leaves the contents out.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectConfigFile")
            .field("root", &self.root)
            .field("path", &self.path)
            .field("hash", &self.hash)
            .finish_non_exhaustive()
    }
}

/// The name an environment has in trust records.
fn env_name(env: EnvId) -> String {
    env.to_string()
}

/// Returns `true` if `path` is `root` or lies under it: a whole-component prefix, so that
/// `/work/app` does not cover `/work/app-other`.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use guru::core::location::EnvPath;
/// use guru::core::trust::covers;
///
/// let root = EnvPath::new("/work/app")?;
/// assert!(covers(&root, &EnvPath::new("/work/app")?));
/// assert!(covers(&root, &EnvPath::new("/work/app/src/a.rs")?));
/// assert!(!covers(&root, &EnvPath::new("/work/app-other")?));
/// assert!(covers(&EnvPath::new("/")?, &EnvPath::new("/work")?));
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn covers(root: &EnvPath, path: &EnvPath) -> bool {
    let root = root.as_bytes();
    let path = path.as_bytes();
    path.starts_with(root)
        && (path.len() == root.len() || root.ends_with(b"/") || path.get(root.len()) == Some(&b'/'))
}

/// The trust records, with lookups and changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustStore {
    records: Vec<SavedTrust>,
}

impl TrustStore {
    /// A store of `records`.
    #[must_use]
    pub fn new(records: Vec<SavedTrust>) -> Self {
        Self { records }
    }

    /// All records, revoked ones included, for the state file.
    #[must_use]
    pub fn records(&self) -> &[SavedTrust] {
        &self.records
    }

    /// The decision that covers `path` in `env`: the record of the nearest root at or above
    /// it, unless that record is revoked.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use guru::core::location::{EnvId, EnvPath};
    /// use guru::core::trust::{TrustDecision, TrustStore};
    ///
    /// let mut store = TrustStore::default();
    /// store.decide(EnvId::Local, &EnvPath::new("/home/u")?, TrustDecision::Trusted, None, 1);
    /// store.decide(EnvId::Local, &EnvPath::new("/home/u/x")?, TrustDecision::Untrusted, None, 2);
    /// let lookup = |p: &str| -> Result<_, Box<dyn std::error::Error>> {
    ///     Ok(store.lookup(EnvId::Local, &EnvPath::new(p)?).map(|r| r.decision))
    /// };
    /// assert_eq!(lookup("/home/u/proj/a.rs")?, Some(TrustDecision::Trusted));
    /// assert_eq!(lookup("/home/u/x/a.rs")?, Some(TrustDecision::Untrusted));
    /// assert_eq!(lookup("/home/user")?, None);
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn lookup(&self, env: EnvId, path: &EnvPath) -> Option<&SavedTrust> {
        let env = env_name(env);
        self.records
            .iter()
            .filter(|r| r.env == env)
            .filter_map(|r| Some((r, r.root_path()?)))
            .filter(|(_, root)| covers(root, path))
            .max_by_key(|(_, root)| root.as_bytes().len())
            .map(|(r, _)| r)
            .filter(|r| r.decision != TrustDecision::Revoked)
    }

    /// The record of exactly `root`, whatever its decision.
    #[must_use]
    pub fn record(&self, env: EnvId, root: &EnvPath) -> Option<&SavedTrust> {
        let env = env_name(env);
        self.records
            .iter()
            .find(|r| r.env == env && r.root_path().as_ref() == Some(root))
    }

    /// Records a decision about `root`, replacing any earlier one for it. The new record is
    /// always newer than the one it replaces, even within the same second, so that merging
    /// state files keeps the later of two decisions.
    pub fn decide(
        &mut self,
        env: EnvId,
        root: &EnvPath,
        decision: TrustDecision,
        config_hash: Option<String>,
        time: u64,
    ) {
        let Some(uri) = path_to_uri(root) else {
            return;
        };
        let time = self
            .record(env.clone(), root)
            .map_or(time, |r| time.max(r.time.saturating_add(1)));
        let env = env_name(env);
        self.records
            .retain(|r| !(r.env == env && r.root_path().as_ref() == Some(root)));
        self.records.push(SavedTrust {
            env,
            root: uri.as_str().to_string(),
            decision,
            config_hash,
            time,
        });
    }

    /// Takes back the decision about `root`; returns `false` if there was none.
    pub fn revoke(&mut self, env: EnvId, root: &EnvPath, time: u64) -> bool {
        let had = self
            .record(env.clone(), root)
            .is_some_and(|r| r.decision != TrustDecision::Revoked);
        if had {
            self.decide(env, root, TrustDecision::Revoked, None, time);
        }
        had
    }
}

/// Merges two lists of trust records: for each environment and root, the newer record wins,
/// and of two made in the same second, `newer`'s.
///
/// # Examples
///
/// ```
/// use guru::core::trust::{SavedTrust, TrustDecision, merge_trust};
///
/// let record = |decision, time| SavedTrust {
///     env: "local".into(),
///     root: "file:///p".into(),
///     decision,
///     config_hash: None,
///     time,
/// };
/// let merged = merge_trust(
///     &[record(TrustDecision::Trusted, 5)],
///     &[record(TrustDecision::Revoked, 7)],
/// );
/// assert_eq!(merged, [record(TrustDecision::Revoked, 7)]);
/// ```
#[must_use]
pub fn merge_trust(older: &[SavedTrust], newer: &[SavedTrust]) -> Vec<SavedTrust> {
    let mut merged: Vec<SavedTrust> = Vec::with_capacity(older.len() + newer.len());
    for record in older.iter().chain(newer) {
        match merged
            .iter_mut()
            .find(|m| m.env == record.env && m.root == record.root)
        {
            Some(existing) if existing.time <= record.time => *existing = record.clone(),
            Some(_) => {}
            None => merged.push(record.clone()),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(p: &str) -> EnvPath {
        EnvPath::new(p).expect("absolute")
    }

    #[test]
    fn a_root_covers_only_paths_under_it() {
        assert!(covers(&path("/a/b"), &path("/a/b")));
        assert!(covers(&path("/a/b"), &path("/a/b/c")));
        assert!(!covers(&path("/a/b"), &path("/a/bc")));
        assert!(covers(&path("/"), &path("/x")));
    }

    #[test]
    fn revoking_asks_again_and_survives_an_older_copy() {
        let mut store = TrustStore::default();
        let root = path("/p");
        store.decide(
            EnvId::Local,
            &root,
            TrustDecision::Trusted,
            Some("ab".into()),
            1,
        );
        let older = store.records().to_vec();
        assert!(store.revoke(EnvId::Local, &root, 2));
        assert!(
            !store.revoke(EnvId::Local, &root, 3),
            "nothing left to revoke"
        );
        assert_eq!(store.lookup(EnvId::Local, &path("/p/a")), None);
        // Another instance saves its older copy afterwards: the revocation stays.
        let merged = merge_trust(store.records(), &older);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].decision, TrustDecision::Revoked);
    }

    #[test]
    fn a_revocation_in_the_same_second_still_wins_a_merge() {
        // Review M5 M-2: the clock has whole seconds, and saves may reach the file in either
        // order; the revocation is still the newer record.
        let mut store = TrustStore::default();
        let root = path("/p");
        store.decide(EnvId::Local, &root, TrustDecision::Trusted, None, 100);
        let trusted = store.records().to_vec();
        assert!(store.revoke(EnvId::Local, &root, 100));
        let revoked = store.records().to_vec();
        assert!(revoked[0].time > trusted[0].time);
        for merged in [
            merge_trust(&trusted, &revoked),
            merge_trust(&revoked, &trusted),
        ] {
            assert_eq!(merged.len(), 1);
            assert_eq!(merged[0].decision, TrustDecision::Revoked);
        }
    }

    #[test]
    fn records_keep_paths_that_are_not_utf8() {
        let root = EnvPath::new(b"/p\xff".to_vec()).expect("absolute");
        let mut store = TrustStore::default();
        store.decide(EnvId::Local, &root, TrustDecision::Trusted, None, 1);
        let child = EnvPath::new(b"/p\xff/a".to_vec()).expect("absolute");
        assert!(store.lookup(EnvId::Local, &child).is_some());
        let json = serde_json::to_string(store.records()).expect("serializes");
        let back: Vec<SavedTrust> = serde_json::from_str(&json).expect("parses");
        assert_eq!(back, store.records());
    }
}

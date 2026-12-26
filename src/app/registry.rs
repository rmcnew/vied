//! The environment registry (design §10.1).
//!
//! The local machine is always there. SSH hosts and containers are created the first time a
//! location names them, by a factory the editor sets up (`app::remote`), and kept for the
//! session; each connects on first use.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use crate::core::location::EnvId;
use crate::env::{EnvHandle, EnvResolver, Environment};

/// Creates the environment of a remote id; `None` if it cannot be used.
pub type EnvFactory = Arc<dyn Fn(&EnvId) -> Option<Arc<dyn Environment>> + Send + Sync>;

/// The remote environments made so far, and how to make more.
struct Remote {
    envs: Mutex<HashMap<EnvId, EnvHandle>>,
    factory: EnvFactory,
}

impl fmt::Debug for Remote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let envs = self.envs.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Remote")
            .field("envs", &envs.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Holds the environments guru uses: the local machine, and SSH hosts and containers created
/// on demand.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use guru::app::registry::EnvRegistry;
/// use guru::core::location::EnvId;
/// use guru::env::{EnvHandle, EnvResolver, LocalEnv};
///
/// let registry = EnvRegistry::new(EnvHandle::new(Arc::new(LocalEnv::new())));
/// assert!(registry.resolve(EnvId::Local).is_some());
/// // Without a factory, remote environments cannot be used.
/// let host: EnvId = "ssh://build".parse()?;
/// assert!(registry.resolve(host).is_none());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct EnvRegistry {
    local: EnvHandle,
    remote: Option<Arc<Remote>>,
}

impl EnvRegistry {
    /// Creates a registry with the local environment only.
    #[must_use]
    pub fn new(local: EnvHandle) -> Self {
        Self {
            local,
            remote: None,
        }
    }

    /// Creates remote environments with `factory` when they are first named.
    #[must_use]
    pub fn with_factory(mut self, factory: EnvFactory) -> Self {
        self.remote = Some(Arc::new(Remote {
            envs: Mutex::new(HashMap::new()),
            factory,
        }));
        self
    }

    /// Returns the local environment.
    #[must_use]
    pub fn local(&self) -> &EnvHandle {
        &self.local
    }

    /// The remote environments created so far.
    #[must_use]
    pub fn remotes(&self) -> Vec<EnvHandle> {
        self.remote.as_ref().map_or_else(Vec::new, |remote| {
            remote
                .envs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .cloned()
                .collect()
        })
    }
}

impl EnvResolver for EnvRegistry {
    fn resolve(&self, id: EnvId) -> Option<EnvHandle> {
        if id.is_local() {
            return Some(self.local.clone());
        }
        let remote = self.remote.as_ref()?;
        let mut envs = remote.envs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(handle) = envs.get(&id) {
            return Some(handle.clone());
        }
        // Creating an environment only builds a value; it connects on first use.
        let handle = EnvHandle::new((remote.factory)(&id)?);
        envs.insert(id, handle.clone());
        Some(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::LocalEnv;
    use crate::testing::MemoryEnv;

    #[test]
    fn remote_environments_are_made_once_and_kept() {
        let made = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&made);
        let factory: EnvFactory = Arc::new(move |id: &EnvId| {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(Arc::new(MemoryEnv::with_id(id.clone())) as Arc<dyn Environment>)
        });
        let registry =
            EnvRegistry::new(EnvHandle::new(Arc::new(LocalEnv::new()))).with_factory(factory);
        let host: EnvId = "ssh://build".parse().expect("id");
        let first = registry.resolve(host.clone()).expect("made");
        let again = registry.resolve(host.clone()).expect("kept");
        assert_eq!((first.id(), again.id()), (host.clone(), host));
        assert_eq!(made.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(registry.remotes().len(), 1);
        assert_eq!(
            registry.resolve(EnvId::Local).map(|e| e.id()),
            Some(EnvId::Local)
        );
    }
}

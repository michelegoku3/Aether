//! Encrypted per-game UCOnline2 form preferences.
//!
//! Deployment state and user choices have different lifecycles: disabling
//! online removes deployed files/state, but must not erase values the user may
//! reuse later. Sensitive backend credentials are protected with Windows DPAPI.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::state_io::{lock, quarantine_corrupt_file, write_atomic};
use crate::online::types::OnlineEnableRequest;

const PREFERENCES_FILE: &str = "uc_online2_preferences.dat";

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct OnlinePreferencesStore {
    #[serde(default)]
    requests: HashMap<u32, OnlineEnableRequest>,
}

impl OnlinePreferencesStore {
    pub fn path(data_root: &Path) -> PathBuf {
        data_root.join("state").join(PREFERENCES_FILE)
    }

    pub fn load(path: &Path) -> Self {
        let encrypted = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                crate::desk_log_warn!(
                    "online",
                    "Could not read {} at {}: {}",
                    PREFERENCES_FILE,
                    path.display(),
                    error
                );
                return Self::default();
            }
        };
        let plain = match crate::core::secure_storage::unprotect(&encrypted) {
            Ok(plain) => plain,
            Err(error) => {
                crate::desk_log_warn!(
                    "online",
                    "Could not decrypt {} at {}: {}",
                    PREFERENCES_FILE,
                    path.display(),
                    error
                );
                quarantine_corrupt_file(path, "online", PREFERENCES_FILE);
                return Self::default();
            }
        };
        match serde_json::from_slice(&plain) {
            Ok(store) => store,
            Err(error) => {
                crate::desk_log_warn!(
                    "online",
                    "Corrupt {} at {}: {}",
                    PREFERENCES_FILE,
                    path.display(),
                    error
                );
                quarantine_corrupt_file(path, "online", PREFERENCES_FILE);
                Self::default()
            }
        }
    }

    fn lock_path(path: &Path) -> PathBuf {
        let mut os = path.as_os_str().to_os_string();
        os.push(".lock");
        PathBuf::from(os)
    }

    pub fn get(&self, app_id: u32) -> Option<OnlineEnableRequest> {
        self.requests.get(&app_id).cloned()
    }

    pub fn upsert(
        &mut self,
        app_id: u32,
        request: OnlineEnableRequest,
        path: &Path,
    ) -> Result<(), String> {
        let _guard = lock(&Self::lock_path(path))?;
        let mut fresh = Self::load(path);
        fresh.requests.insert(app_id, request);
        fresh.save(path)?;
        self.requests = fresh.requests;
        Ok(())
    }

    pub fn remove(&mut self, app_id: u32, path: &Path) -> Result<(), String> {
        let _guard = lock(&Self::lock_path(path))?;
        let mut fresh = Self::load(path);
        fresh.requests.remove(&app_id);
        fresh.save(path)?;
        self.requests = fresh.requests;
        Ok(())
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let plain = serde_json::to_vec(self)
            .map_err(|error| format!("Could not serialize online preferences: {error}"))?;
        let encrypted = crate::core::secure_storage::protect(&plain)?;
        write_atomic(path, &encrypted)
    }
}

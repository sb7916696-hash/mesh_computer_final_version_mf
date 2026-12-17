//! Persistent node identity and the loopback control token.
//!
//! The identity must survive restarts: the coordinator treats a re-registration
//! with the same id as the same device, and the desktop app recognises its own
//! agent by id.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub node_id: String,
    /// Bearer token for the loopback control API. Never sent to the coordinator.
    pub control_token: String,
}

impl Identity {
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("creating {}", data_dir.display()))?;
        let path = data_dir.join("identity.json");
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(identity) = serde_json::from_str::<Identity>(&raw) {
                return Ok(identity);
            }
        }
        let identity = Identity {
            node_id: format!("node-{}", uuid::Uuid::new_v4().simple()),
            control_token: uuid::Uuid::new_v4().simple().to_string(),
        };
        let raw = serde_json::to_string_pretty(&identity)?;
        std::fs::write(&path, raw).with_context(|| format!("writing {}", path.display()))?;
        Ok(identity)
    }

    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("identity.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_stable_across_loads() {
        let dir = std::env::temp_dir().join(format!("mesh-id-{}", uuid::Uuid::new_v4()));
        let a = Identity::load_or_create(&dir).unwrap();
        let b = Identity::load_or_create(&dir).unwrap();
        assert_eq!(a.node_id, b.node_id);
        assert_eq!(a.control_token, b.control_token);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_identity_is_replaced_not_fatal() {
        let dir = std::env::temp_dir().join(format!("mesh-id-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("identity.json"), "not json").unwrap();
        let id = Identity::load_or_create(&dir).unwrap();
        assert!(id.node_id.starts_with("node-"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

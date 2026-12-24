//! Stand-in for builds without `streamlabs-tiktok`: it never loads, so every managed
//! command reports `MISSING` and the watcher never starts.
use super::{Category, Settings, Snapshot, MISSING};
use std::sync::Arc;

pub struct Service;
impl Service {
    pub async fn load() -> Result<Arc<Self>, String> {
        Err(MISSING.into())
    }
    pub async fn login(self: &Arc<Self>) -> Result<(), String> {
        Err(MISSING.into())
    }
    pub async fn cancel_login(&self) -> Result<(), String> {
        Err(MISSING.into())
    }
    pub async fn connect(&self, _token: String) -> Result<(), String> {
        Err(MISSING.into())
    }
    pub async fn disconnect(&self) -> Result<(), String> {
        Err(MISSING.into())
    }
    pub async fn check_access(&self) -> Result<(), String> {
        Err(MISSING.into())
    }
    pub async fn confirm_ended(&self) -> Result<(), String> {
        Err(MISSING.into())
    }
    pub async fn room_unfinished(&self) -> bool {
        false
    }
    pub async fn snapshot(&self) -> Snapshot {
        Snapshot {
            username: None,
            can_be_live: None,
            phase: "unavailable",
            needs_recovery: false,
            error: Some(MISSING.into()),
            encrypted: None,
        }
    }
    pub async fn binding(&self) -> Option<(String, String)> {
        None
    }
    pub async fn secrets(&self) -> Vec<String> {
        Vec::new()
    }
    pub async fn categories(&self, _query: &str) -> Result<Vec<Category>, String> {
        Err(MISSING.into())
    }
    pub async fn observe(&self, _config: Option<(&str, Settings)>, _active: bool, _ready: bool) {}
}

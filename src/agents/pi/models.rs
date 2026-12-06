//! pi's catalog of models: `~/.pi/agent/models-store.json`.

use std::fs;

use serde_json::Value;

use super::home;
use crate::agents::kit::str_field;

/// A model's context window from pi's own catalog of models (`~/.pi/agent/models-store.json`).
/// Read only when the model changes.
pub fn window(provider: &str, model: &str) -> Option<u64> {
    let text = fs::read_to_string(home().join(".pi/agent/models-store.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.get(provider)?
        .get("models")?
        .as_array()?
        .iter()
        .find(|m| str_field(m, "id") == Some(model))?
        .get("contextWindow")?
        .as_u64()
}

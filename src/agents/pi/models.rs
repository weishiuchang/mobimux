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

/// The provider's cheapest model that takes text, by input price, from pi's catalog.
pub fn cheapest(provider: &str) -> Option<String> {
    let text = fs::read_to_string(home().join(".pi/agent/models-store.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    cheapest_in(&v, provider)
}

fn cheapest_in(catalog: &Value, provider: &str) -> Option<String> {
    let price = |m: &Value| m.get("cost")?.get("input")?.as_f64();
    let text_in = |m: &Value| {
        m.get("input")
            .and_then(Value::as_array)
            .is_none_or(|i| i.iter().any(|x| x.as_str() == Some("text")))
    };
    catalog
        .get(provider)?
        .get("models")?
        .as_array()?
        .iter()
        .filter(|m| text_in(m))
        .filter_map(|m| Some((price(m)?, str_field(m, "id")?)))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id.to_string())
}

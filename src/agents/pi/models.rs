//! pi's models: the context window from its catalog (`~/.pi/agent/models-store.json`), and the
//! models the user's pi offers for a new session (`pi --list-models`, as its `/model` picker
//! lists them, with the extensions the user has installed).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Mutex;

use super::home;
use crate::agents::kit::str_field;

/// How long the model list is kept before pi is asked again.
const KEEP: Duration = Duration::from_secs(10 * 60);
/// Upper bound on cached per-folder model catalogs.
const MAX_FOLDERS: usize = 64;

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

/// pi's available models, as `provider/model`, kept a while: asking starts pi.
#[derive(Default)]
pub struct Catalog {
    /// The list per folder: extensions there can add models.
    found: Mutex<HashMap<PathBuf, (Instant, Vec<String>)>>,
}

impl Catalog {
    /// The models `pi --list-models` shows in `dir`, the user's pi as they run it (their
    /// extensions included). Empty when pi cannot list them.
    pub async fn list(&self, dir: &Path) -> Vec<String> {
        {
            let found = self.found.lock().await;
            if let Some((at, models)) = found.get(dir)
                && at.elapsed() < KEEP
            {
                return models.clone();
            }
        }
        let started = Instant::now();
        let models = super::providers::pi(&["--list-models"], dir)
            .await
            .map(|table| parse(&table))
            .unwrap_or_default();
        tracing::info!(
            models = models.len(),
            ms = started.elapsed().as_millis(),
            "pi's models for a folder"
        );
        if !models.is_empty() {
            let mut found = self.found.lock().await;
            let now = Instant::now();
            found.retain(|_, (at, _)| now.saturating_duration_since(*at) < KEEP);
            if !found.contains_key(dir)
                && found.len() >= MAX_FOLDERS
                && let Some(oldest) = found
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(k, _)| k.clone())
            {
                found.remove(&oldest);
            }
            found.insert(dir.to_path_buf(), (now, models.clone()));
        }
        models
    }
}

/// The models in `pi --list-models`' table, each `provider/model` as `--model` takes it.
fn parse(table: &str) -> Vec<String> {
    let mut lines = table.lines();
    let header = lines.next().unwrap_or_default();
    if !header.starts_with("provider") || !header.contains("model") {
        return Vec::new();
    }
    let mut models: Vec<String> = lines
        .filter_map(|line| {
            let columns: Vec<&str> = line.split_whitespace().collect();
            (columns.len() >= 6).then(|| format!("{}/{}", columns[0], columns[1]))
        })
        .collect();
    models.sort();
    models.dedup();
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_model_table() {
        let table = "provider        model                context  max-out  thinking  images\n\
                     example-ai      acme/model-pro       1.0M  32K  yes  no\n\
                     cloud-ml        acme/model-fast      1.0M  32.8K  yes  no    \n\
                     example-ai      acme/model-pro       1.0M  32K  yes  no\n";
        assert_eq!(
            parse(table),
            ["cloud-ml/acme/model-fast", "example-ai/acme/model-pro"]
        );
        assert!(parse("No models available.\n").is_empty());
        assert!(parse("").is_empty());
    }
}

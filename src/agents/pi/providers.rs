//! Which of the user's extensions adds a provider pi does not have built in, so a suggestion run,
//! which loads no extensions, can load that one. pi records no link from a provider to the
//! extension that registered it, so each extension is loaded alone and pi lists its models
//! (`pi --no-extensions -e <extension> --list-models`, a fraction of a second each).

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use super::home;

/// How long an answer is kept before pi is asked again.
const KEEP: Duration = Duration::from_secs(10 * 60);
/// How long one pi run may take.
const RUN: Duration = Duration::from_secs(10);

/// The extension each provider needs, as found.
#[derive(Default)]
pub struct Providers {
    /// By provider: when it was looked up, and the extension (None: built in, or nowhere).
    found: Mutex<HashMap<String, (Instant, Option<String>)>>,
}

impl Providers {
    /// The extension that adds `provider`, as `-e` takes it: None when pi has the provider with no
    /// extensions, or when no extension of the user's adds it. pi runs in `dir`.
    pub async fn extension(&self, provider: &str, dir: &Path) -> Option<String> {
        // Held while pi runs, so suggestions at the same time look a provider up once.
        let mut found = self.found.lock().await;
        if let Some((at, extension)) = found.get(provider)
            && at.elapsed() < KEEP
        {
            return extension.clone();
        }
        let extension = find(provider, dir).await;
        found.retain(|_, (at, _)| at.elapsed() < KEEP);
        found.insert(provider.to_string(), (Instant::now(), extension.clone()));
        extension
    }
}

async fn find(provider: &str, dir: &Path) -> Option<String> {
    if lists(provider, None, dir).await {
        return None;
    }
    for extension in extensions(dir).await {
        if lists(provider, Some(&extension), dir).await {
            return Some(extension);
        }
    }
    None
}

/// Whether pi, with no extensions but `extension`, has a model of `provider`.
async fn lists(provider: &str, extension: Option<&str>, dir: &Path) -> bool {
    let mut args = vec!["--no-extensions"];
    if let Some(e) = extension {
        args.extend(["-e", e]);
    }
    args.push("--list-models");
    pi(&args, dir)
        .await
        .is_some_and(|table| has_provider(&table, provider))
}

/// The user's extensions, as `-e` takes them: each installed package (`pi list`), then each entry
/// of pi's extensions folder.
async fn extensions(dir: &Path) -> Vec<String> {
    let mut all = pi(&["list"], dir)
        .await
        .map(|text| packages(&text))
        .unwrap_or_default();
    let mut own: Vec<String> = fs::read_dir(home().join(".pi/agent/extensions"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| e.path().to_str().map(String::from))
        .collect();
    own.sort();
    for e in own {
        if !all.contains(&e) {
            all.push(e);
        }
    }
    all
}

/// pi's output for `args`, when it succeeds in time.
pub(super) async fn pi(args: &[&str], dir: &Path) -> Option<String> {
    let run = tokio::process::Command::new(super::Pi::PROGRAM)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(RUN, run).await.ok()?.ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The package folders in `pi list` output: under each source, its folder, indented.
fn packages(text: &str) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('/') && !all.iter().any(|p| p == line) {
            all.push(line.to_string());
        }
    }
    all
}

/// Whether `pi --list-models` output, a table of provider, model and more under a heading, has a
/// row of `provider`.
fn has_provider(table: &str, provider: &str) -> bool {
    table
        .lines()
        .skip(1)
        .any(|l| l.split_whitespace().next() == Some(provider))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_installed_packages() {
        let text = "User packages:\n  npm:@acme/pi-gateway\n    /home/u/.pi/agent/npm/node_modules/@acme/pi-gateway\n  /home/u/src/ext\n    /home/u/src/ext\n";
        assert_eq!(
            packages(text),
            [
                "/home/u/.pi/agent/npm/node_modules/@acme/pi-gateway",
                "/home/u/src/ext"
            ]
        );
        assert!(packages("No packages installed.\n").is_empty());
    }

    #[test]
    fn finds_a_provider_in_the_model_table() {
        let table = "provider  model        context  max-out  thinking  images\n\
                     gateway   big-model    400K     128K     yes       yes\n\
                     local     small-model  32K      8K       no        no\n";
        assert!(has_provider(table, "gateway"));
        assert!(has_provider(table, "local"));
        assert!(!has_provider(table, "provider"));
        assert!(!has_provider(table, "big-model"));
        assert!(!has_provider("No models available.\n", "No"));
    }
}

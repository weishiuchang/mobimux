//! Private, bounded speaker voiceprints shared by Settings and the local voice daemon.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

pub const MAX_VOICE_SAMPLES: usize = 16;
pub const MAX_EMBEDDING_DIM: usize = 2048;
pub const MAX_LABEL_CHARS: usize = 60;
/// How far the learned voice moves towards each new utterance.
const LEARN_RATE: f32 = 0.05;
/// The least cosine between the learned voice and the middle of the recorded samples.
const LEARN_MIN_LIKENESS: f32 = 0.8;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VoiceSample {
    pub id: String,
    pub label: String,
    pub created_at: u64,
    pub duration_ms: u32,
    pub embedding: Vec<f32>,
}

/// The owner's voice as heard in use: it starts at the middle of the recorded samples and moves a
/// little with each utterance that is surely theirs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Learned {
    embedding: Vec<f32>,
    utterances: u32,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VoiceSampleSummary {
    pub id: String,
    pub label: String,
    pub created_at: u64,
    pub duration_ms: u32,
}

impl From<&VoiceSample> for VoiceSampleSummary {
    fn from(sample: &VoiceSample) -> Self {
        Self {
            id: sample.id.clone(),
            label: sample.label.clone(),
            created_at: sample.created_at,
            duration_ms: sample.duration_ms,
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TreeSpeaker {
    pub ready: bool,
    pub model: String,
    pub enrolled: bool,
    pub model_mismatch: bool,
    pub corrupt: bool,
    pub samples: Vec<VoiceSampleSummary>,
    /// How many utterances the voiceprint has learned from since the samples last changed.
    pub learned: u32,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct DaemonSpeakerProfile {
    pub model: String,
    pub embeddings: Vec<Vec<f32>>,
    pub learned: Option<Vec<f32>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    model: String,
    #[serde(default)]
    dim: usize,
    #[serde(default)]
    samples: Vec<VoiceSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    learned: Option<Learned>,
    #[serde(skip)]
    corrupt: bool,
}

pub struct VoiceprintStore {
    path: PathBuf,
    write_lock: Mutex<()>,
    data: Mutex<Data>,
    revision: AtomicU64,
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn new_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no randomness: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn normalize_embedding(mut embedding: Vec<f32>) -> Result<Vec<f32>> {
    if !(1..=MAX_EMBEDDING_DIM).contains(&embedding.len()) {
        bail!("Speaker embedding must have 1 to {MAX_EMBEDDING_DIM} values");
    }
    if embedding.iter().any(|v| !v.is_finite()) {
        bail!("Speaker embedding contains a non-finite value");
    }
    let norm = embedding
        .iter()
        .map(|v| f64::from(*v) * f64::from(*v))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm <= f64::MIN_POSITIVE {
        bail!("Speaker embedding must have a non-zero finite magnitude");
    }
    for value in &mut embedding {
        *value = (f64::from(*value) / norm) as f32;
    }
    if embedding
        .iter()
        .any(|v| !v.is_finite() || *v != 0.0 && v.abs() > 1.0)
    {
        bail!("Speaker embedding could not be normalized");
    }
    Ok(embedding)
}

fn validate(data: &Data) -> Result<()> {
    if data.samples.len() > MAX_VOICE_SAMPLES {
        bail!("voiceprint has more than {MAX_VOICE_SAMPLES} samples");
    }
    if data.samples.is_empty() {
        if !data.model.is_empty() || data.dim != 0 || data.learned.is_some() {
            bail!("empty voiceprint has stale model metadata");
        }
        return Ok(());
    }
    if data.model.trim().is_empty() || !(1..=MAX_EMBEDDING_DIM).contains(&data.dim) {
        bail!("voiceprint has invalid model metadata");
    }
    let mut ids = std::collections::BTreeSet::new();
    for sample in &data.samples {
        if sample.id.is_empty()
            || !ids.insert(sample.id.as_str())
            || sample.label.trim().is_empty()
            || sample.label.chars().count() > MAX_LABEL_CHARS
            || sample.embedding.len() != data.dim
        {
            bail!("voiceprint contains an invalid sample");
        }
        normalize_embedding(sample.embedding.clone())?;
    }
    if let Some(learned) = &data.learned {
        if learned.embedding.len() != data.dim {
            bail!("voiceprint contains an invalid learned voice");
        }
        normalize_embedding(learned.embedding.clone())?;
    }
    Ok(())
}

fn middle(samples: &[VoiceSample], dim: usize) -> Result<Vec<f32>> {
    let mut sum = vec![0.0; dim];
    for sample in samples {
        for (total, value) in sum.iter_mut().zip(&sample.embedding) {
            *total += value;
        }
    }
    normalize_embedding(sum)
}

impl VoiceprintStore {
    pub fn open(path: PathBuf) -> Self {
        let data = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Data>(&bytes)
                .context("parsing voiceprints")
                .and_then(|data| {
                    validate(&data)?;
                    Ok(data)
                }) {
                Ok(data) => data,
                Err(e) => {
                    tracing::warn!(path = %path.display(), "voiceprint file is corrupt; speaker verification will fail closed: {e:#}");
                    Data {
                        corrupt: true,
                        ..Data::default()
                    }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::default(),
            Err(e) => {
                tracing::warn!(path = %path.display(), "voiceprint file is unreadable; speaker verification will fail closed: {e}");
                Data {
                    corrupt: true,
                    ..Data::default()
                }
            }
        };
        Self {
            path,
            write_lock: Mutex::new(()),
            data: Mutex::new(data),
            revision: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_writes(&self) -> std::sync::MutexGuard<'_, ()> {
        self.write_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, data: &Data) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(data)?;
        crate::store::write_private(&self.path, &bytes).context("saving speaker voiceprints")
    }

    fn changed(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    pub fn add_sample(
        &self,
        model: &str,
        label: &str,
        duration_ms: u32,
        embedding: Vec<f32>,
    ) -> Result<VoiceSampleSummary> {
        let model = model.trim();
        if model.is_empty() || model.chars().count() > 200 || model.chars().any(|c| c.is_control())
        {
            bail!("Voice service returned an invalid speaker model name");
        }
        let label = label.trim();
        if label.is_empty()
            || label.chars().count() > MAX_LABEL_CHARS
            || label.chars().any(|c| c.is_control())
        {
            bail!("Voice sample label must be 1 to {MAX_LABEL_CHARS} printable characters");
        }
        let embedding = normalize_embedding(embedding)?;
        let _write = self.lock_writes();
        let (next, summary) = {
            let current = self.lock();
            if !current.samples.is_empty() && current.model != model {
                bail!(
                    "Voiceprint uses a different speaker model; reset the voiceprint before enrolling again"
                );
            }
            if current.samples.len() >= MAX_VOICE_SAMPLES {
                bail!(
                    "A voiceprint can hold at most {MAX_VOICE_SAMPLES} samples; delete one first"
                );
            }
            if !current.samples.is_empty() && current.dim != embedding.len() {
                bail!(
                    "Voice sample has a different embedding size; reset the voiceprint before enrolling again"
                );
            }

            let sample = VoiceSample {
                id: new_id()?,
                label: label.to_string(),
                created_at: unix_secs(),
                duration_ms,
                embedding,
            };
            let summary = VoiceSampleSummary::from(&sample);
            let mut next = current.clone();
            if next.corrupt {
                next.samples.clear();
                next.model.clear();
                next.dim = 0;
            }
            next.model = model.to_string();
            next.dim = sample.embedding.len();
            next.samples.push(sample);
            next.learned = None;
            (next, summary)
        };
        self.save(&next)?;
        {
            let mut current = self.lock();
            *current = next;
            current.corrupt = false;
            self.changed();
        }
        Ok(summary)
    }

    pub fn delete_sample(&self, id: &str) -> Result<bool> {
        let _write = self.lock_writes();
        let next = {
            let current = self.lock();
            let Some(index) = current.samples.iter().position(|sample| sample.id == id) else {
                return Ok(false);
            };
            let mut next = current.clone();
            next.samples.remove(index);
            next.learned = None;
            if next.samples.is_empty() {
                next.model.clear();
                next.dim = 0;
            }
            next
        };
        self.save(&next)?;
        {
            let mut current = self.lock();
            *current = next;
            current.corrupt = false;
            self.changed();
        }
        Ok(true)
    }

    /// Moves the learned voice a little towards an utterance the daemon found to be surely the
    /// owner's. Returns false when it would end too far from the recorded samples, or they have
    /// changed meanwhile.
    pub fn learn(&self, model: &str, embedding: Vec<f32>) -> Result<bool> {
        let heard = normalize_embedding(embedding)?;
        let _write = self.lock_writes();
        let next = {
            let current = self.lock();
            if current.samples.is_empty() || current.model != model || current.dim != heard.len() {
                return Ok(false);
            }
            let middle = middle(&current.samples, current.dim)?;
            let (from, utterances) = match &current.learned {
                Some(learned) => (&learned.embedding, learned.utterances),
                None => (&middle, 0),
            };
            let moved = normalize_embedding(
                from.iter()
                    .zip(&heard)
                    .map(|(old, new)| old * (1.0 - LEARN_RATE) + new * LEARN_RATE)
                    .collect(),
            )?;
            let likeness: f32 = moved.iter().zip(&middle).map(|(a, b)| a * b).sum();
            if likeness < LEARN_MIN_LIKENESS {
                return Ok(false);
            }
            let mut next = current.clone();
            next.learned = Some(Learned {
                embedding: moved,
                utterances: utterances.saturating_add(1),
            });
            next
        };
        self.save(&next)?;
        *self.lock() = next;
        self.changed();
        Ok(true)
    }

    /// Goes back to the recorded samples alone. Returns whether there was anything to forget.
    pub fn forget_learned(&self) -> Result<bool> {
        let _write = self.lock_writes();
        let next = {
            let current = self.lock();
            if current.learned.is_none() {
                return Ok(false);
            }
            Data {
                learned: None,
                ..current.clone()
            }
        };
        self.save(&next)?;
        *self.lock() = next;
        self.changed();
        Ok(true)
    }

    pub fn clear(&self) -> Result<()> {
        let _write = self.lock_writes();
        {
            let current = self.lock();
            if current.samples.is_empty()
                && current.model.is_empty()
                && current.dim == 0
                && !current.corrupt
            {
                return Ok(());
            }
        }
        let next = Data::default();
        self.save(&next)?;
        {
            let mut current = self.lock();
            *current = next;
            current.corrupt = false;
            self.changed();
        }
        Ok(())
    }

    pub fn summary(&self, daemon_ready: bool, daemon_model: &str) -> TreeSpeaker {
        let data = self.lock();
        let enrolled = !data.corrupt && !data.samples.is_empty();
        TreeSpeaker {
            ready: daemon_ready,
            model: if daemon_model.is_empty() {
                data.model.clone()
            } else {
                daemon_model.to_string()
            },
            enrolled,
            model_mismatch: enrolled && !daemon_model.is_empty() && data.model != daemon_model,
            corrupt: data.corrupt,
            samples: data.samples.iter().map(VoiceSampleSummary::from).collect(),
            learned: data.learned.as_ref().map_or(0, |l| l.utterances),
        }
    }

    pub fn profile_for_daemon(&self) -> Option<DaemonSpeakerProfile> {
        let data = self.lock();
        (!data.corrupt && !data.samples.is_empty()).then(|| DaemonSpeakerProfile {
            model: data.model.clone(),
            embeddings: data
                .samples
                .iter()
                .map(|sample| sample.embedding.clone())
                .collect(),
            learned: data.learned.as_ref().map(|l| l.embedding.clone()),
        })
    }

    pub fn is_enrolled(&self) -> bool {
        let data = self.lock();
        !data.corrupt && !data.samples.is_empty()
    }

    pub fn is_corrupt(&self) -> bool {
        self.lock().corrupt
    }

    pub fn is_enrolled_or_corrupt(&self) -> bool {
        let data = self.lock();
        !data.corrupt && !data.samples.is_empty() || data.corrupt
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn store(name: &str) -> (VoiceprintStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-voiceprint-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (VoiceprintStore::open(dir.join("voiceprints.json")), dir)
    }

    fn add(store: &VoiceprintStore, label: &str) -> VoiceSampleSummary {
        store
            .add_sample("speaker-v1", label, 2_400, vec![3.0, 4.0])
            .unwrap()
    }

    #[test]
    fn add_delete_clear_and_revision_persist_without_exposing_embeddings() {
        let (store, dir) = store("lifecycle");
        assert!(!store.is_enrolled());
        let rev = store.revision();
        let first = add(&store, "Primary");
        let second = add(&store, "Secondary");
        assert!(store.revision() > rev);
        assert_eq!(store.summary(true, "speaker-v1").samples.len(), 2);
        assert_eq!(
            store.profile_for_daemon().unwrap().embeddings[0],
            vec![0.6, 0.8]
        );

        let wire = serde_json::to_value(store.summary(true, "speaker-v1")).unwrap();
        assert!(wire["samples"][0].get("embedding").is_none());
        assert!(wire["samples"][1].get("embedding").is_none());

        assert!(store.delete_sample(&first.id).unwrap());
        assert!(!store.delete_sample("missing").unwrap());
        assert!(store.delete_sample(&second.id).unwrap());
        assert!(!store.is_enrolled());
        assert!(store.profile_for_daemon().is_none());
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("voiceprints.json")).unwrap()).unwrap();
        assert_eq!(raw["model"], "");
        assert_eq!(raw["dim"], 0);

        add(&store, "Again");
        store.clear().unwrap();
        assert!(!store.is_enrolled());
        assert!(!store.is_corrupt());
        assert!(store.summary(true, "speaker-v1").samples.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn learning_moves_a_little_persists_and_stays_near_the_samples() {
        let (store, dir) = store("learn");
        assert!(!store.learn("speaker-v1", vec![1.0, 0.0]).unwrap());
        store
            .add_sample("speaker-v1", "Primary", 2_400, vec![1.0, 0.0])
            .unwrap();
        assert!(!store.learn("other-model", vec![1.0, 0.0]).unwrap());
        assert!(!store.learn("speaker-v1", vec![1.0, 0.0, 0.0]).unwrap());
        assert!(store.profile_for_daemon().unwrap().learned.is_none());

        let revision = store.revision();
        assert!(store.learn("speaker-v1", vec![0.8, 0.6]).unwrap());
        assert!(store.revision() > revision);
        let once = store.profile_for_daemon().unwrap();
        assert_eq!(once.embeddings, vec![vec![1.0, 0.0]]);
        let once = once.learned.unwrap();
        assert!(once[1] > 0.02 && once[1] < 0.04, "{once:?}");

        // A voice far from the samples pulls it only to the limit.
        let taken = (0..200)
            .filter(|_| store.learn("speaker-v1", vec![0.0, 1.0]).unwrap())
            .count();
        assert!(taken < 200);
        assert!(store.profile_for_daemon().unwrap().learned.unwrap()[0] >= LEARN_MIN_LIKENESS);

        let learned = store.summary(true, "speaker-v1").learned;
        assert_eq!(learned as usize, taken + 1);
        let reopened = VoiceprintStore::open(dir.join("voiceprints.json"));
        assert_eq!(reopened.summary(true, "speaker-v1").learned, learned);

        assert!(store.forget_learned().unwrap());
        assert!(!store.forget_learned().unwrap());
        assert_eq!(store.summary(true, "speaker-v1").samples.len(), 1);

        assert!(store.learn("speaker-v1", vec![0.8, 0.6]).unwrap());
        store
            .add_sample("speaker-v1", "Second", 2_400, vec![1.0, 0.0])
            .unwrap();
        assert_eq!(store.summary(true, "speaker-v1").learned, 0);
        store.clear().unwrap();
        assert!(!store.learn("speaker-v1", vec![1.0, 0.0]).unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clear_empty_store_is_a_noop_without_disk_or_revision_change() {
        let (store, dir) = store("clear-noop");
        let path = dir.join("voiceprints.json");
        let revision = store.revision();
        store.clear().unwrap();
        assert_eq!(store.revision(), revision);
        assert!(!path.exists());

        crate::store::write_private(&path, b"{}").unwrap();
        let before = std::fs::read(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        store.clear().unwrap();
        assert_eq!(store.revision(), revision);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn enforces_sample_limit_and_valid_embeddings() {
        let (store, dir) = store("limits");
        for i in 0..MAX_VOICE_SAMPLES {
            add(&store, &format!("Sample {i}"));
        }
        assert!(
            store
                .add_sample("speaker-v1", "Too many", 1_000, vec![1.0])
                .is_err()
        );
        assert!(
            store
                .add_sample("speaker-v1", "Empty", 1_000, vec![])
                .is_err()
        );
        assert!(
            store
                .add_sample("speaker-v1", "Zero", 1_000, vec![0.0, 0.0])
                .is_err()
        );
        assert!(
            store
                .add_sample("speaker-v1", "Nan", 1_000, vec![f32::NAN])
                .is_err()
        );
        assert!(store.add_sample("", "Model", 1_000, vec![1.0]).is_err());
        assert!(
            store
                .add_sample(
                    "speaker-v1",
                    &"x".repeat(MAX_LABEL_CHARS + 1),
                    1_000,
                    vec![1.0]
                )
                .is_err()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_files_fail_closed_until_reset_or_new_enrollment() {
        let (_store, dir) = store("corrupt");
        crate::store::write_private(&dir.join("voiceprints.json"), b"{not json").unwrap();
        let store = VoiceprintStore::open(dir.join("voiceprints.json"));
        assert!(store.is_corrupt());
        assert!(!store.is_enrolled());
        assert!(store.profile_for_daemon().is_none());
        let summary = store.summary(false, "");
        assert!(summary.corrupt);
        assert!(!summary.enrolled);

        add(&store, "Fresh start");
        assert!(!store.is_corrupt());
        assert!(store.is_enrolled());
        drop(store);

        std::fs::write(
            dir.join("voiceprints.json"),
            serde_json::to_vec(&serde_json::json!({
                "model": "speaker-v1",
                "dim": 2,
                "samples": [{
                    "id": "one", "label": "Owner", "created_at": 1,
                    "duration_ms": 1000, "embedding": [0.0, 0.0]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let invalid = VoiceprintStore::open(dir.join("voiceprints.json"));
        assert!(invalid.is_corrupt());
        assert!(invalid.profile_for_daemon().is_none());
        invalid.clear().unwrap();
        assert!(!invalid.is_corrupt());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_model_or_dimension_mismatch() {
        let (store, dir) = store("model-mismatch");
        add(&store, "Primary");
        let error = store
            .add_sample("speaker-v2", "Other", 1_000, vec![1.0, 0.0])
            .unwrap_err()
            .to_string();
        assert!(error.contains("reset the voiceprint"));
        assert!(
            store
                .add_sample("speaker-v1", "Wrong size", 1_000, vec![1.0])
                .is_err()
        );
        let summary = store.summary(true, "speaker-v2");
        assert!(summary.model_mismatch);
        assert!(summary.enrolled);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn writes_private_file_inside_private_directory() {
        let (store, dir) = store("permissions");
        add(&store, "Primary");
        let file_mode = std::fs::metadata(dir.join("voiceprints.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reloads_saved_samples_and_summaries() {
        let (store, dir) = store("reload");
        let first = add(&store, "Primary");
        let second = add(&store, "Secondary");
        drop(store);
        let reopened = VoiceprintStore::open(dir.join("voiceprints.json"));
        assert!(!reopened.is_corrupt());
        assert!(reopened.is_enrolled());
        assert_eq!(reopened.revision(), 0);
        assert_eq!(
            reopened.summary(true, "speaker-v1").samples,
            vec![first, second]
        );
        assert_eq!(reopened.profile_for_daemon().unwrap().embeddings.len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}

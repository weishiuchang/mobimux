//! What Jarvis heard and did, and the sound the user saved when it went wrong: kept only while the
//! user has the history on, only on this machine, and only for a while.

use std::collections::VecDeque;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::write_private;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const KEEP_NOTES_MS: u64 = DAY_MS;
const KEEP_CLIPS_MS: u64 = 7 * DAY_MS;
const MAX_NOTES: usize = 2000;
const MAX_CLIPS: usize = 20;
const MAX_TEXT_CHARS: usize = 1000;
/// Half a minute of 16-bit sound at 16 kHz, and a little over.
const MAX_SOUND_BYTES: usize = 1_000_000;
/// How far back the notes saved with a clip go.
const CLIP_NOTES_MS: u64 = 2 * 60 * 1000;

/// One thing that happened, as the daemon or the page tells it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// When, in milliseconds since 1970; set here, never by the sender.
    #[serde(default)]
    pub at: u64,
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

/// One saved clip, as the list shows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Clip {
    pub id: u64,
    pub secs: f64,
}

/// A clip on its way in from a page.
struct Incoming {
    id: u64,
    mic: Vec<u8>,
    played: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sound {
    Mic,
    Played,
}

pub struct JarvisHistory {
    dir: PathBuf,
    notes: Mutex<VecDeque<Note>>,
    incoming: Mutex<Option<Incoming>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("could not delete {}", path.display()))
        }
        _ => Ok(()),
    }
}

impl JarvisHistory {
    pub fn open(state_dir: &Path) -> Self {
        let dir = state_dir.join("jarvis-history");
        let notes = std::fs::read_to_string(dir.join("notes.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        JarvisHistory {
            dir,
            notes: Mutex::new(notes),
            incoming: Mutex::new(None),
        }
    }

    fn notes_path(&self) -> PathBuf {
        self.dir.join("notes.jsonl")
    }

    pub fn add(&self, note: Note) -> Result<()> {
        self.add_at(note, now_ms())
    }

    fn add_at(&self, mut note: Note, now: u64) -> Result<()> {
        note.at = now;
        for s in [&mut note.kind, &mut note.text, &mut note.why] {
            if let Some((cut, _)) = s.char_indices().nth(MAX_TEXT_CHARS) {
                s.truncate(cut);
            }
        }
        let mut line = serde_json::to_string(&note)?;
        line.push('\n');
        let mut notes = self.notes.lock().unwrap();
        notes.push_back(note);
        // Rewritten only now and then, so that a note costs one appended line.
        if notes.len() > MAX_NOTES + MAX_NOTES / 10 {
            let extra = notes.len() - MAX_NOTES;
            notes.drain(..extra);
            return self.rewrite(&notes);
        }
        let path = self.notes_path();
        if !path.exists() {
            return self.rewrite(&notes);
        }
        std::fs::OpenOptions::new()
            .append(true)
            .mode(0o600)
            .open(&path)?
            .write_all(line.as_bytes())?;
        Ok(())
    }

    fn rewrite(&self, notes: &VecDeque<Note>) -> Result<()> {
        if notes.is_empty() {
            return remove(&self.notes_path());
        }
        let mut all = String::new();
        for n in notes {
            all.push_str(&serde_json::to_string(n)?);
            all.push('\n');
        }
        write_private(&self.notes_path(), all.as_bytes())
    }

    /// Forgets every note. Clips stay: the user saved those one by one.
    pub fn clear(&self) -> Result<()> {
        let mut notes = self.notes.lock().unwrap();
        notes.clear();
        *self.incoming.lock().unwrap() = None;
        self.rewrite(&notes)
    }

    /// Deletes what is past its time.
    pub fn prune(&self) -> Result<()> {
        self.prune_at(now_ms())
    }

    fn prune_at(&self, now: u64) -> Result<()> {
        {
            let mut notes = self.notes.lock().unwrap();
            let before = notes.len();
            notes.retain(|n| now.saturating_sub(n.at) < KEEP_NOTES_MS);
            if notes.len() != before {
                self.rewrite(&notes)?;
            }
        }
        for clip in self.clips() {
            if now.saturating_sub(clip.id) >= KEEP_CLIPS_MS {
                self.delete_clip(clip.id)?;
            }
        }
        Ok(())
    }

    /// The saved clips, newest first. A clip's id is when it was saved.
    fn clips(&self) -> Vec<Clip> {
        let mut clips: Vec<Clip> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name();
                let id = name.to_str()?.strip_suffix(".mic")?.parse().ok()?;
                Some(Clip {
                    id,
                    secs: e.metadata().ok()?.len() as f64 / 32_000.0,
                })
            })
            .collect();
        clips.sort_by_key(|c| std::cmp::Reverse(c.id));
        clips
    }

    /// What the page shows: the notes, oldest first, and the clips.
    pub fn view(&self) -> Value {
        json!({
            "t": "jarvis.history",
            "notes": *self.notes.lock().unwrap(),
            "clips": self.clips(),
        })
    }

    pub fn delete_clip(&self, id: u64) -> Result<()> {
        for part in ["json", "played", "mic"] {
            remove(&self.dir.join(format!("{id}.{part}")))?;
        }
        Ok(())
    }

    /// Takes one piece of a clip that a page is sending. Another page's unfinished clip gives way.
    pub fn clip_part(&self, id: u64, sound: Sound, bytes: &[u8]) -> Result<()> {
        let mut incoming = self.incoming.lock().unwrap();
        if incoming.as_ref().is_none_or(|c| c.id != id) {
            *incoming = Some(Incoming {
                id,
                mic: Vec::new(),
                played: Vec::new(),
            });
        }
        let clip = incoming.as_mut().expect("just set");
        let to = match sound {
            Sound::Mic => &mut clip.mic,
            Sound::Played => &mut clip.played,
        };
        if to.len() + bytes.len() > MAX_SOUND_BYTES {
            *incoming = None;
            bail!("The recording is too long");
        }
        to.extend_from_slice(bytes);
        Ok(())
    }

    /// Saves the clip a page has sent, with the notes around it. `about` is what the page and the
    /// settings say of it, for playing it back.
    pub fn save_clip(&self, id: u64, about: Value) -> Result<()> {
        self.save_clip_at(id, about, now_ms())
    }

    fn save_clip_at(&self, id: u64, about: Value, now: u64) -> Result<()> {
        let clip = self.incoming.lock().unwrap().take();
        let Some(clip) = clip.filter(|c| c.id == id && !c.mic.is_empty()) else {
            bail!("The recording did not arrive in full; try again");
        };
        ensure!(
            clip.mic.len() == clip.played.len() && clip.mic.len().is_multiple_of(2),
            "The recording did not arrive in full; try again"
        );
        let notes: Vec<Note> = self
            .notes
            .lock()
            .unwrap()
            .iter()
            .filter(|n| now.saturating_sub(n.at) < CLIP_NOTES_MS)
            .cloned()
            .collect();
        let about = json!({ "at": now, "about": about, "notes": notes });
        write_private(
            &self.dir.join(format!("{now}.json")),
            about.to_string().as_bytes(),
        )?;
        write_private(&self.dir.join(format!("{now}.played")), &clip.played)?;
        // Last, as this is the file that makes it a clip.
        write_private(&self.dir.join(format!("{now}.mic")), &clip.mic)?;
        for old in self.clips().into_iter().skip(MAX_CLIPS) {
            self.delete_clip(old.id)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-test-history-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn note(kind: &str, text: &str) -> Note {
        Note {
            kind: kind.into(),
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn notes_survive_a_restart_last_a_day_and_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = scratch("notes");
        let h = JarvisHistory::open(&dir);
        h.add_at(note("heard", "one"), 1000).unwrap();
        h.add_at(note("heard", &"é".repeat(5000)), 2000).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&h.notes_path()), 0o600);
        assert_eq!(mode(&h.dir), 0o700);

        let h = JarvisHistory::open(&dir);
        let notes = h.view()["notes"].clone();
        assert_eq!(
            (&notes[0]["text"], &notes[0]["at"]),
            (&json!("one"), &json!(1000))
        );
        assert_eq!(
            notes[1]["text"].as_str().unwrap().chars().count(),
            MAX_TEXT_CHARS
        );
        h.prune_at(1000 + KEEP_NOTES_MS).unwrap();
        assert_eq!(
            JarvisHistory::open(&dir).view()["notes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        h.clear().unwrap();
        assert!(!h.notes_path().exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn notes_are_bounded() {
        let dir = scratch("bounded");
        let h = JarvisHistory::open(&dir);
        for i in 0..MAX_NOTES + MAX_NOTES / 10 + 1 {
            h.add_at(note("heard", &i.to_string()), 1000).unwrap();
        }
        assert_eq!(h.notes.lock().unwrap().len(), MAX_NOTES);
        let kept = std::fs::read_to_string(h.notes_path()).unwrap();
        assert_eq!(kept.lines().count(), MAX_NOTES);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_clip_is_saved_whole_with_its_notes_and_goes_after_a_week() {
        let dir = scratch("clips");
        let h = JarvisHistory::open(&dir);
        h.add_at(note("heard", "long ago"), 1000).unwrap();
        h.add_at(note("heard", "soft"), 500_000).unwrap();
        assert!(
            h.save_clip_at(7, json!({}), 500_000).is_err(),
            "nothing sent"
        );
        h.clip_part(7, Sound::Mic, &[1, 0, 2, 0]).unwrap();
        assert!(h.save_clip_at(7, json!({}), 500_000).is_err(), "half sent");
        h.clip_part(7, Sound::Mic, &[1, 0]).unwrap();
        h.clip_part(7, Sound::Mic, &[2, 0]).unwrap();
        h.clip_part(7, Sound::Played, &[0; 4]).unwrap();
        h.save_clip_at(7, json!({"mode": "call"}), 500_000).unwrap();
        assert_eq!(
            std::fs::read(h.dir.join("500000.mic")).unwrap(),
            [1, 0, 2, 0]
        );
        let about: Value =
            serde_json::from_slice(&std::fs::read(h.dir.join("500000.json")).unwrap()).unwrap();
        assert_eq!(about["about"]["mode"], "call");
        assert_eq!(about["notes"].as_array().unwrap().len(), 1);
        assert_eq!(about["notes"][0]["text"], "soft");

        h.clear().unwrap();
        assert_eq!(h.clips().len(), 1, "clearing the notes keeps the clips");
        h.prune_at(500_000 + KEEP_CLIPS_MS).unwrap();
        assert_eq!(std::fs::read_dir(&h.dir).unwrap().count(), 0);

        assert!(
            h.clip_part(8, Sound::Mic, &vec![0; MAX_SOUND_BYTES + 2])
                .is_err()
        );
        for i in 1..=MAX_CLIPS as u64 + 2 {
            h.clip_part(i, Sound::Mic, &[0, 0]).unwrap();
            h.clip_part(i, Sound::Played, &[0, 0]).unwrap();
            h.save_clip_at(i, json!({}), i).unwrap();
        }
        assert_eq!(h.clips().len(), MAX_CLIPS);
        assert_eq!(h.clips()[0].id, MAX_CLIPS as u64 + 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

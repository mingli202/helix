//! Persistent history
//!
//! Stores visited files in a file on disk so that when opening back Helix one can go straight back
//! to where they left off
//!
//! Keeps only 5 entries per workspace, and drops the oldest entry when max MAX_ENTRIES is reached.

use std::{
    cmp::Reverse,
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::data_dir;

const MAX_PER_WORKSPACE: usize = 5;
const MAX_ENTRIES: usize = 500;

#[derive(Serialize, Deserialize)]
pub struct PersistentFileEntry {
    /// the actual path of the buffer
    pub path: PathBuf,
    /// the workspace of the path
    pub workspace: PathBuf,
    /// last visited time since epoch
    pub last_visited: SystemTime,
    /// mouse pos line
    pub line: usize,
    /// mouse pos col
    pub column: usize,
}

/// adds a new entry to the entries, dropping the oldest entry if full
fn add_entry(entries: &mut Vec<PersistentFileEntry>, new_entry: PersistentFileEntry) {
    let old_entry = entries
        .iter_mut()
        .find(|entry| entry.workspace == new_entry.workspace && entry.path == new_entry.path);

    match old_entry {
        None => entries.push(new_entry),
        Some(old_entry) => {
            if new_entry.last_visited >= old_entry.last_visited {
                *old_entry = new_entry;
            }
        }
    };

    entries.sort_unstable_by_key(|entry| Reverse(entry.last_visited));

    let mut workspace_entries: HashMap<PathBuf, usize> = HashMap::new();
    entries.retain(|e| {
        let n = workspace_entries.entry(e.workspace.clone()).or_default();
        *n += 1;
        *n <= MAX_PER_WORKSPACE
    });
    entries.truncate(MAX_ENTRIES);
}

/// the path to the file_history
fn persistent_history_path() -> PathBuf {
    data_dir().join("file_history.toml")
}

pub fn load_entries() -> anyhow::Result<Vec<PersistentFileEntry>> {
    let history_path = persistent_history_path();
    if let Some(parent) = history_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let s = fs::read(history_path)?;
    let de: Vec<PersistentFileEntry> = toml::from_slice(&s)?;

    Ok(de)
}

fn write_entries<P: AsRef<Path>>(
    history_path: P,
    parent: &Path,
    new_entry: PersistentFileEntry,
) -> anyhow::Result<()> {
    let s = fs::read(&history_path)?;
    let mut entries: Vec<PersistentFileEntry> = toml::from_slice(&s)?;

    add_entry(&mut entries, new_entry);

    let serialized_str = toml::to_string(&entries)?;

    let mut tmp = NamedTempFile::new_in(&parent)?;
    tmp.write_all(serialized_str.as_bytes())?;
    tmp.persist(history_path)?;

    Ok(())
}

/// Reads history file and updates it
pub fn update_entries(new_entry: PersistentFileEntry) -> anyhow::Result<()> {
    let history_path = persistent_history_path();
    let Some(parent) = history_path.parent() else {
        anyhow::bail!("expected history file to have a parent");
    };
    fs::create_dir_all(parent)?;

    let lock_file_path = history_path.with_extension("lock");
    let lock_file = fs::File::create(lock_file_path)?;
    lock_file.lock()?;

    let res = write_entries(&history_path, parent, new_entry);

    lock_file.unlock()?;

    res
}

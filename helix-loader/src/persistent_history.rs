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
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::anyhow;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{data_dir, find_workspace};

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
    /// cursor line, zero indexed
    pub line: usize,
    /// cursor column, zero indexed
    pub column: usize,
}

#[derive(Serialize, Deserialize, Default)]
struct History {
    entry: Vec<PersistentFileEntry>,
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

/// reads the history from the given history file path with the first being the most recent
fn read_history<P: AsRef<Path>>(history_path: P) -> anyhow::Result<Vec<PersistentFileEntry>> {
    let s = match fs::read(history_path) {
        Ok(s) => s,
        Err(err) => {
            if let ErrorKind::NotFound = err.kind() {
                return Ok(vec![]);
            }
            return Err(anyhow!(err));
        }
    };
    let de: History = toml::from_slice(&s)?;
    let mut entries = de.entry;
    entries.sort_unstable_by_key(|entry| Reverse(entry.last_visited));

    Ok(entries)
}

/// returns all history entries sorted with the first being the most recent
fn load_entries() -> anyhow::Result<Vec<PersistentFileEntry>> {
    let history_path = persistent_history_path();
    if let Some(parent) = history_path.parent() {
        fs::create_dir_all(parent)?;
    }

    read_history(history_path)
}

/// returns the history entries for the current workspace
/// sorted with the first being the most recent. Files that do not exist (anymore) are left out.
pub fn load_entries_for_current_workspace() -> anyhow::Result<Vec<PersistentFileEntry>> {
    let entries = load_entries()?;
    let workspace = find_workspace().0;
    let filtered_entries = entries
        .into_iter()
        .filter(|e| e.workspace == workspace && e.path.exists())
        .collect();

    Ok(filtered_entries)
}

/// loads the entries, updates it with the new entry, and writes back to the file
/// must be called with the lock file held
fn write_entries<P: AsRef<Path>>(
    history_path: P,
    parent: &Path,
    new_entry: PersistentFileEntry,
) -> anyhow::Result<()> {
    let mut entries = read_history(&history_path)?;

    add_entry(&mut entries, new_entry);

    let serialized_str = toml::to_string(&History { entry: entries })?;

    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(serialized_str.as_bytes())?;
    tmp.persist(history_path)?;

    Ok(())
}

/// Whether the file belongs to git itself, like `COMMIT_EDITMSG`
fn is_git_file(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == ".git")
}

/// Reads history file and updates it
pub fn update_entries(new_entry: PersistentFileEntry) -> anyhow::Result<()> {
    if is_git_file(&new_entry.path) {
        return Ok(());
    }
    update_history_file(&persistent_history_path(), new_entry)
}

fn update_history_file(history_path: &Path, new_entry: PersistentFileEntry) -> anyhow::Result<()> {
    let Some(parent) = history_path.parent() else {
        anyhow::bail!("expected history file to have a parent");
    };
    fs::create_dir_all(parent)?;

    let lock_file_path = history_path.with_extension("lock");
    let lock_file = fs::File::create(lock_file_path)?;
    lock_file.lock()?;

    let res = write_entries(history_path, parent, new_entry);

    lock_file.unlock()?;

    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn entry(workspace: &str, path: &str, secs: u64) -> PersistentFileEntry {
        PersistentFileEntry {
            path: path.into(),
            workspace: workspace.into(),
            last_visited: SystemTime::UNIX_EPOCH + Duration::from_secs(secs),
            line: secs as usize,
            column: 0,
        }
    }

    fn paths(entries: &[PersistentFileEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.path.to_str().unwrap()).collect()
    }

    #[test]
    fn written_entries_can_be_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data").join("file_history.toml");
        assert!(read_history(&file).unwrap().is_empty());

        update_history_file(&file, entry("/w", "/w/a", 1)).unwrap();
        update_history_file(&file, entry("/w", "/w/b", 2)).unwrap();
        update_history_file(&file, entry("/w", "/w/a", 3)).unwrap();

        let entries = read_history(&file).unwrap();
        assert_eq!(paths(&entries), ["/w/a", "/w/b"]);
        assert_eq!(entries[0].line, 3);
        assert_eq!(
            entries[0].last_visited,
            SystemTime::UNIX_EPOCH + Duration::from_secs(3)
        );
    }

    #[test]
    fn oldest_entries_are_dropped_per_workspace() {
        let mut entries = Vec::new();
        add_entry(&mut entries, entry("/other", "/other/x", 0));
        for (i, path) in ["/w/a", "/w/b", "/w/c", "/w/d", "/w/e", "/w/f"]
            .iter()
            .enumerate()
        {
            add_entry(&mut entries, entry("/w", path, i as u64 + 1));
        }
        assert_eq!(
            paths(&entries),
            ["/w/f", "/w/e", "/w/d", "/w/c", "/w/b", "/other/x"]
        );
    }

    #[test]
    fn older_visit_does_not_replace_a_newer_one() {
        let mut entries = Vec::new();
        add_entry(&mut entries, entry("/w", "/w/a", 5));
        add_entry(&mut entries, entry("/w", "/w/a", 4));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].line, 5);
    }

    #[test]
    fn git_files_are_recognized() {
        assert!(is_git_file(Path::new("/w/.git/COMMIT_EDITMSG")));
        assert!(!is_git_file(Path::new("/w/.github/ci.yml")));
        assert!(!is_git_file(Path::new("/w/.gitignore")));
    }
}

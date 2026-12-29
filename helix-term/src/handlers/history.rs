use std::time::SystemTime;

use helix_core::coords_at_pos;
use helix_event::register_hook;
use helix_loader::persistent_history::{self, PersistentFileEntry};
use helix_view::{
    events::{DocumentFocusLost, DocumentWillHide},
    handlers::Handlers,
    DocumentId, Editor, ViewId,
};

/// Whether the history may be used. Integration tests must not touch the history of the user who
/// runs them, so they have to choose another file first.
fn is_enabled() -> bool {
    !cfg!(feature = "integration") || persistent_history::has_custom_history_file()
}

/// Loads the history of the current workspace, with the most recent entry first.
pub(crate) fn load() -> anyhow::Result<Vec<PersistentFileEntry>> {
    if !is_enabled() {
        return Ok(Vec::new());
    }
    persistent_history::load_entries_for_current_workspace()
}

/// Creates the history entry of a document with the cursor it has in `view`. Returns `None` for
/// documents without a path.
fn entry_for(editor: &Editor, doc: DocumentId, view: ViewId) -> Option<PersistentFileEntry> {
    // An empty scratch buffer is already removed when it loses focus.
    let doc = editor.document(doc)?;
    let path = doc.path()?.to_path_buf();
    let text = doc.text().slice(..);
    let pos = coords_at_pos(text, doc.selections().get(&view)?.primary().cursor(text));

    Some(PersistentFileEntry {
        path,
        workspace: helix_loader::find_workspace().0,
        last_visited: SystemTime::now(),
        line: pos.row,
        column: pos.col,
    })
}

/// Writes the entry to disk. Blocks while another instance is writing.
fn record(entry: PersistentFileEntry) {
    if !is_enabled() {
        return;
    }
    if let Err(err) = persistent_history::update_entries(entry) {
        log::error!("failed to record file history: {err}");
    }
}

/// Records the focused document. Does nothing if all views are closed.
pub(crate) fn record_focused(editor: &Editor) {
    let entry = editor
        .tree
        .try_get(editor.tree.focus)
        .and_then(|view| entry_for(editor, view.doc, view.id));
    if let Some(entry) = entry {
        record(entry);
    }
}

pub(super) fn register_hooks(_handlers: &Handlers) {
    register_hook!(move |event: &mut DocumentFocusLost<'_>| {
        if let Some(entry) = entry_for(event.editor, event.doc, event.view) {
            tokio::task::spawn_blocking(move || record(entry));
        }
        Ok(())
    });

    register_hook!(move |event: &mut DocumentWillHide<'_>| {
        // NOTE: not in the background. This may be the last view, and tasks that did not start yet
        // are dropped when the editor quits.
        if let Some(entry) = entry_for(event.editor, event.doc, event.view) {
            record(entry);
        }
        Ok(())
    });
}

use std::time::SystemTime;

use helix_core::coords_at_pos;
use helix_event::register_hook;
use helix_loader::persistent_history::{update_entries, PersistentFileEntry};
use helix_view::{
    events::{DocumentDidClose, DocumentFocusLost},
    handlers::Handlers,
    Document, ViewId,
};

/// Creates the history entry of a document that is being left.
///
/// The cursor is taken from `view` if the document has a selection there, then from any other
/// view, then from the last view that was closed. Returns `None` for documents without a path or
/// that were never in a view.
pub(crate) fn entry_for(doc: &Document, view: ViewId) -> Option<PersistentFileEntry> {
    let path = doc.path()?.to_path_buf();
    let selections = doc.selections();
    let pos = selections
        .get(&view)
        .or_else(|| selections.values().next())
        .map(|selection| {
            let text = doc.text().slice(..);
            coords_at_pos(text, selection.primary().cursor(text))
        })
        .or(doc.last_cursor)?;

    Some(PersistentFileEntry {
        path,
        workspace: helix_loader::find_workspace().0,
        last_visited: SystemTime::now(),
        line: pos.row,
        column: pos.col,
    })
}

/// Writes the entry to disk. Blocks while another instance is writing.
pub(crate) fn record(entry: PersistentFileEntry) {
    // Integration tests must not write to the history of the user who runs them.
    if cfg!(feature = "integration") {
        return;
    }
    if let Err(err) = update_entries(entry) {
        log::error!("failed to record file history: {err}");
    }
}

pub(super) fn register_hooks(_handlers: &Handlers) {
    register_hook!(move |event: &mut DocumentFocusLost<'_>| {
        let editor = &*event.editor;
        // An empty scratch buffer is already removed at this point.
        let entry = editor
            .document(event.doc)
            .and_then(|doc| entry_for(doc, editor.tree.focus));
        if let Some(entry) = entry {
            tokio::task::spawn_blocking(move || record(entry));
        }
        Ok(())
    });

    register_hook!(move |event: &mut DocumentDidClose<'_>| {
        if let Some(entry) = entry_for(&event.doc, event.editor.tree.focus) {
            tokio::task::spawn_blocking(move || record(entry));
        }
        Ok(())
    });
}

use std::time::SystemTime;

use helix_core::coords_at_pos;
use helix_event::register_hook;
use helix_loader::persistent_history::{update_entries, PersistentFileEntry};
use helix_view::{
    events::{DocumentDidClose, DocumentFocusLost},
    handlers::Handlers,
};

pub(super) fn register_hooks(_handlers: &Handlers) {
    register_hook!(move |event: &mut DocumentFocusLost<'_>| {
        let editor = &*event.editor;

        let Some(doc) = editor.document(event.doc) else {
            return Ok(());
        };

        let Some(path) = doc.path() else {
            return Ok(());
        };

        let path = path.to_path_buf();
        let workspace = helix_loader::find_workspace().0;
        let last_visited = SystemTime::now();

        let Some(selection) = doc
            .selections()
            .get(&editor.tree.focus)
            .or_else(|| doc.selections().values().next())
        else {
            return Ok(());
        };
        let text = doc.text().slice(..);
        let pos = coords_at_pos(text, selection.primary().cursor(text));

        update_entries(PersistentFileEntry {
            path,
            workspace,
            last_visited,
            line: pos.row,
            column: pos.col,
        })
    });

    register_hook!(move |event: &mut DocumentDidClose<'_>| {
        let doc = &event.doc;

        let Some(path) = doc.path() else {
            return Ok(());
        };

        let path = path.to_path_buf();
        let workspace = helix_loader::find_workspace().0;
        let last_visited = SystemTime::now();

        let Some(pos) = doc.last_cursor else {
            return Ok(());
        };

        update_entries(PersistentFileEntry {
            path,
            workspace,
            last_visited,
            line: pos.row,
            column: pos.col,
        })
    });
}

use helix_event::register_hook;
use helix_view::events::DocumentFocusLost;
use helix_view::handlers::Handlers;

use crate::job::{self};
use crate::ui;

pub(super) fn register_hooks(_handlers: &Handlers) {
    register_hook!(move |_event: &mut DocumentFocusLost<'_>| {
        // BUG: runs after all keys that are already queued. A prompt opened right after the switch,
        // as in a mapping `["goto_next_buffer", "command_mode"]`, is closed too. See
        // docs/assumptions/events.md.
        job::dispatch_blocking(move |_, compositor| {
            if compositor.find::<ui::Prompt>().is_some() {
                // BUG: the prompt gets no `Abort`, so the selection of an unfinished search stays,
                // for example. See docs/assumptions/ui.md
                compositor.remove_type::<ui::Prompt>();
            }
        });
        Ok(())
    });
}

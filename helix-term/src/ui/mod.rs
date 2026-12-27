mod completion;
pub(crate) mod diagnostics_hover;
pub(crate) mod diagnostics_styles;
mod document;
pub(crate) mod editor;
mod info;
pub mod lsp;
mod markdown;
pub mod menu;
pub mod overlay;
pub mod picker;
pub mod popup;
pub mod prompt;
mod select;
mod spinner;
mod statusline;
mod text;
mod text_decorations;

use crate::compositor::Compositor;
use crate::job::{self, Callback};
use crate::ui::picker::PickerCustomKeyCb;
use crate::{ctrl, filter_picker_entry, ui};
pub use completion::Completion;
pub use editor::EditorView;
use helix_stdx::path::canonicalize;
use helix_stdx::rope;
use helix_view::theme::Style;
pub use markdown::Markdown;
pub use menu::Menu;
pub use picker::{Column as PickerColumn, FileLocation, Picker};
pub use popup::Popup;
pub use prompt::{Prompt, PromptEvent};
pub use select::Select;
pub use spinner::{ProgressSpinners, Spinner};
pub use text::Text;

use helix_view::{view::Jump, Editor};
use tui::text::{Span, Spans};

use std::path::Path;
use std::{error::Error, path::PathBuf};

struct Utf8PathBuf {
    path: String,
    is_dir: bool,
    is_symlink: bool,
}

impl AsRef<str> for Utf8PathBuf {
    fn as_ref(&self) -> &str {
        &self.path
    }
}

pub fn prompt(
    cx: &mut crate::commands::Context,
    prompt: std::borrow::Cow<'static, str>,
    history_register: Option<char>,
    completion_fn: impl FnMut(&Editor, &str) -> Vec<prompt::Completion> + 'static,
    callback_fn: impl FnMut(&mut crate::compositor::Context, &str, PromptEvent) + 'static,
) {
    let mut prompt = Prompt::new(prompt, history_register, completion_fn, callback_fn);
    // Calculate the initial completion
    prompt.recalculate_completion(cx.editor);
    cx.push_layer(Box::new(prompt));
}

pub fn prompt_with_input(
    cx: &mut crate::commands::Context,
    prompt: std::borrow::Cow<'static, str>,
    input: String,
    history_register: Option<char>,
    completion_fn: impl FnMut(&Editor, &str) -> Vec<prompt::Completion> + 'static,
    callback_fn: impl FnMut(&mut crate::compositor::Context, &str, PromptEvent) + 'static,
) {
    let prompt = Prompt::new(prompt, history_register, completion_fn, callback_fn)
        .with_line(input, cx.editor);
    cx.push_layer(Box::new(prompt));
}

pub fn regex_prompt(
    cx: &mut crate::commands::Context,
    prompt: std::borrow::Cow<'static, str>,
    history_register: Option<char>,
    completion_fn: impl FnMut(&Editor, &str) -> Vec<prompt::Completion> + 'static,
    fun: impl Fn(&mut crate::compositor::Context, rope::Regex, PromptEvent) + 'static,
) {
    raw_regex_prompt(
        cx,
        prompt,
        history_register,
        completion_fn,
        move |cx, regex, _, event| fun(cx, regex, event),
    );
}
pub fn raw_regex_prompt(
    cx: &mut crate::commands::Context,
    prompt: std::borrow::Cow<'static, str>,
    history_register: Option<char>,
    completion_fn: impl FnMut(&Editor, &str) -> Vec<prompt::Completion> + 'static,
    fun: impl Fn(&mut crate::compositor::Context, rope::Regex, &str, PromptEvent) + 'static,
) {
    let (view, doc) = current!(cx.editor);
    let doc_id = view.doc;
    let view_id = view.id;
    // Stored as a jump so that it is mapped through edits made while the prompt is open, such
    // as an async format. Creating a jump needs the pending changes committed.
    doc.append_changes_to_history(view);
    let saved_selection = Jump::new(doc, doc.selection(view.id).clone());
    let saved_offset = doc.view_offset(view.id);
    let config = cx.editor.config();

    let mut prompt = Prompt::new(
        prompt,
        history_register,
        completion_fn,
        move |cx: &mut crate::compositor::Context, input: &str, event: PromptEvent| {
            let doc = doc!(cx.editor, &doc_id);
            let snapshot = saved_selection.selection(doc);
            let mut offset_snapshot = saved_offset;
            offset_snapshot.anchor = offset_snapshot.anchor.min(doc.text().len_chars());

            match event {
                PromptEvent::Abort => {
                    let doc = doc_mut!(cx.editor, &doc_id);
                    let view = view_mut!(cx.editor, view_id);
                    doc.set_selection(view.id, snapshot.clone());
                    doc.set_view_offset(view.id, offset_snapshot);
                }
                PromptEvent::Update | PromptEvent::Validate => {
                    // skip empty input
                    if input.is_empty() {
                        return;
                    }

                    let case_insensitive = if config.search.smart_case {
                        !input.chars().any(char::is_uppercase)
                    } else {
                        false
                    };

                    let is_crlf = doc!(cx.editor).line_ending == helix_core::LineEnding::Crlf;
                    match rope::RegexBuilder::new()
                        .syntax(
                            rope::Config::new()
                                .case_insensitive(case_insensitive)
                                .multi_line(true)
                                .crlf(is_crlf),
                        )
                        .build(input)
                    {
                        Ok(regex) => {
                            let doc = doc_mut!(cx.editor, &doc_id);
                            let view = view_mut!(cx.editor, view_id);

                            // revert state to what it was before the last update
                            doc.set_selection(view.id, snapshot.clone());

                            if event == PromptEvent::Validate {
                                // Equivalent to push_jump to store selection just before jump
                                view.push_jump_to(doc, snapshot.clone());
                            }

                            fun(cx, regex, input, event);

                            let (view, doc) = current!(cx.editor);
                            view.ensure_cursor_in_view(doc, config.scrolloff);
                        }
                        Err(err) => {
                            let doc = doc_mut!(cx.editor, &doc_id);
                            let view = view_mut!(cx.editor, view_id);
                            doc.set_selection(view.id, snapshot.clone());
                            doc.set_view_offset(view.id, offset_snapshot);

                            if event == PromptEvent::Validate {
                                let callback = async move {
                                    let call: job::Callback = Callback::EditorCompositor(Box::new(
                                        move |_editor: &mut Editor, compositor: &mut Compositor| {
                                            let contents = Text::new(format!("{}", err));
                                            let size = compositor.size();
                                            let popup = Popup::new("invalid-regex", contents)
                                                .position(Some(helix_core::Position::new(
                                                    size.height as usize - 2, // 2 = statusline + commandline
                                                    0,
                                                )))
                                                .auto_close(true);
                                            compositor.replace_or_push("invalid-regex", popup);
                                        },
                                    ));
                                    Ok(call)
                                };

                                cx.jobs.callback(callback);
                            }
                        }
                    }
                }
            }
        },
    )
    .with_language("regex", std::sync::Arc::clone(&cx.editor.syn_loader));
    // Calculate initial completion
    prompt.recalculate_completion(cx.editor);
    // prompt
    cx.push_layer(Box::new(prompt));
}

/// We want to exclude files that the editor can't handle yet
fn get_excluded_types() -> ignore::types::Types {
    use ignore::types::TypesBuilder;
    let mut type_builder = TypesBuilder::new();
    type_builder
        .add(
            "compressed",
            "*.{zip,gz,bz2,zst,lzo,sz,tgz,tbz2,lz,lz4,lzma,lzo,z,Z,xz,7z,rar,cab}",
        )
        .expect("Invalid type definition");
    type_builder.negate("all");
    type_builder
        .build()
        .expect("failed to build excluded_types")
}

#[derive(Debug)]
pub struct FilePickerData {
    root: PathBuf,
    directory_style: Style,
}
type FilePicker = Picker<PathBuf, FilePickerData>;

pub fn file_picker(editor: &Editor, root: PathBuf) -> FilePicker {
    use ignore::WalkBuilder;
    use std::time::Instant;

    let config = editor.config();
    let data = FilePickerData {
        root: root.clone(),
        directory_style: editor.theme.get("ui.text.directory"),
    };

    let now = Instant::now();

    let dedup_symlinks = config.file_picker.deduplicate_links;
    let absolute_root = root.canonicalize().unwrap_or_else(|_| root.clone());

    let mut walk_builder = WalkBuilder::new(&root);

    let mut files = walk_builder
        .hidden(config.file_picker.hidden)
        .parents(config.file_picker.parents)
        .ignore(config.file_picker.ignore)
        .follow_links(config.file_picker.follow_symlinks)
        .git_ignore(config.file_picker.git_ignore)
        .git_global(config.file_picker.git_global)
        .git_exclude(config.file_picker.git_exclude)
        .sort_by_file_name(|name1, name2| name1.cmp(name2))
        .max_depth(config.file_picker.max_depth)
        .filter_entry(move |entry| filter_picker_entry(entry, &absolute_root, dedup_symlinks))
        .add_custom_ignore_filename(helix_loader::config_dir().join("ignore"))
        .add_custom_ignore_filename(".helix/ignore")
        .types(get_excluded_types())
        .build()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.path().is_file() {
                return None;
            }
            Some(entry.into_path())
        });
    log::debug!("file_picker init {:?}", Instant::now().duration_since(now));

    let columns = [PickerColumn::new(
        "path",
        |item: &PathBuf, data: &FilePickerData| {
            let path = item.strip_prefix(&data.root).unwrap_or(item);
            let mut spans = Vec::with_capacity(3);
            if let Some(dirs) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                spans.extend([
                    Span::styled(dirs.to_string_lossy(), data.directory_style),
                    Span::styled(std::path::MAIN_SEPARATOR_STR, data.directory_style),
                ]);
            }
            let filename = path
                .file_name()
                .expect("normalized paths can't end in `..`")
                .to_string_lossy();
            spans.push(Span::raw(filename));
            Spans::from(spans).into()
        },
    )];
    let picker = Picker::new(columns, 0, [], data, move |cx, path: &PathBuf, action| {
        if let Err(e) = cx.editor.open(path, action) {
            let err = if let Some(err) = e.source() {
                format!("{}", err)
            } else {
                format!("unable to open \"{}\"", path.display())
            };
            cx.editor.set_error(err);
        }
    })
    .with_preview(|_editor, path| Some((path.as_path().into(), None)));
    let injector = picker.injector();
    let timeout = std::time::Instant::now() + std::time::Duration::from_millis(30);

    let mut hit_timeout = false;
    for file in &mut files {
        if injector.push(file).is_err() {
            break;
        }
        if std::time::Instant::now() >= timeout {
            hit_timeout = true;
            break;
        }
    }
    if hit_timeout {
        std::thread::spawn(move || {
            for file in files {
                if injector.push(file).is_err() {
                    break;
                }
            }
        });
    }
    picker
}

type FileExplorer = Picker<(PathBuf, bool), (PathBuf, Style)>;

pub fn file_explorer(root: PathBuf, editor: &Editor) -> Result<FileExplorer, std::io::Error> {
    file_explorer_with_initial_cursor(root, editor, |editor, directory_content| {
        // Focus the current buffer's file, or the directory under `root` that contains it.
        helix_view::current_ref!(editor)
            .1
            .path()
            .map_or(0, |doc_path| {
                get_initial_cursor_position_of(directory_content, doc_path)
            })
    })
}

/// returns the position of the given target
fn get_initial_cursor_position_of(directory_content: &[(PathBuf, bool)], target: &Path) -> u32 {
    directory_content
        .iter()
        .position(|(path, is_dir)| target == path || (*is_dir && target.starts_with(path)))
        .unwrap_or(0) as u32
}

/// the file explorer with an initial cursor fn
fn file_explorer_with_initial_cursor(
    root: PathBuf,
    editor: &Editor,
    initial_cursor_fn: impl Fn(&Editor, &[(PathBuf, bool)]) -> u32,
) -> Result<FileExplorer, std::io::Error> {
    let directory_style = editor.theme.get("ui.text.directory");
    let directory_content = directory_content(&root, editor)?;

    let initial_cursor = initial_cursor_fn(editor, &directory_content);

    let columns = [PickerColumn::new(
        "path",
        |(path, is_dir): &(PathBuf, bool), (root, directory_style): &(PathBuf, Style)| {
            let name = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
            if *is_dir {
                Span::styled(format!("{}/", name), *directory_style).into()
            } else {
                name.into()
            }
        },
    )];

    let root1 = root.clone();
    let root2 = root.clone();
    let root3 = root.clone();

    let picker = Picker::new(
        columns,
        0,
        directory_content,
        (root.clone(), directory_style),
        move |cx, (path, is_dir): &(PathBuf, bool), action| {
            if *is_dir {
                let new_root = helix_stdx::path::normalize(path);
                let callback = Box::pin(async move {
                    let call: Callback =
                        Callback::EditorCompositor(Box::new(move |editor, compositor| {
                            if let Ok(picker) = file_explorer(new_root, editor) {
                                compositor.push(Box::new(overlay::overlaid(picker)));
                            }
                        }));
                    Ok(call)
                });
                cx.jobs.callback(callback);
            } else if let Err(e) = cx.editor.open(path, action) {
                let err = if let Some(err) = e.source() {
                    format!("{}", err)
                } else {
                    format!("unable to open \"{}\"", path.display())
                };
                cx.editor.set_error(err);
            }
        },
    )
    .with_initial_cursor(initial_cursor)
    .with_preview(|_editor, (path, _is_dir)| Some((path.as_path().into(), None)))
    .with_custom_key_cb_many(vec![
        // NOTE: custom keys win over the picker's own, so ctrl-c doesn't close the explorer. The
        // key table in book/src/keymap.md still lists the old alt keys.
        // See docs/assumptions/render.md.
        (ctrl!('c'), explorer_new_file(root1)),
        // BUG: delete, rename and new file open their prompt in a job, after all keys that are
        // already queued. `<C-x>y<ret>` from a macro or typed fast opens a file that matches "y".
        // See docs/assumptions/ui.md
        (ctrl!('x'), explorer_delete_file(root2)),
        (ctrl!('r'), explorer_rename()),
        (ctrl!('o'), explorer_directory_up(root3)),
        (ctrl!('g'), explorer_focus_current()),
    ]);

    Ok(picker)
}

fn directory_content(root: &Path, editor: &Editor) -> Result<Vec<(PathBuf, bool)>, std::io::Error> {
    use ignore::WalkBuilder;

    let config = editor.config();

    let mut walk_builder = WalkBuilder::new(root);

    let mut content: Vec<(PathBuf, bool)> = walk_builder
        .hidden(config.file_explorer.hidden)
        .parents(config.file_explorer.parents)
        .ignore(config.file_explorer.ignore)
        .follow_links(config.file_explorer.follow_symlinks)
        .git_ignore(config.file_explorer.git_ignore)
        .git_global(config.file_explorer.git_global)
        .git_exclude(config.file_explorer.git_exclude)
        .max_depth(Some(1))
        .add_custom_ignore_filename(helix_loader::config_dir().join("ignore"))
        .add_custom_ignore_filename(".helix/ignore")
        .types(get_excluded_types())
        .build()
        .filter_map(|entry| {
            entry
                .map(|entry| {
                    let path = entry.path();
                    let is_dir = path.is_dir();
                    let mut path = path.to_path_buf();
                    if is_dir && path != root && config.file_explorer.flatten_dirs {
                        while let Some(single_child_directory) = get_child_if_single_dir(&path) {
                            path = single_child_directory;
                        }
                    }
                    (path, is_dir)
                })
                .ok()
                .filter(|entry| entry.0 != root)
        })
        .collect();

    content.sort_by(|(path1, is_dir1), (path2, is_dir2)| (!is_dir1, path1).cmp(&(!is_dir2, path2)));

    if root.parent().is_some() {
        content.insert(0, (root.join(".."), true));
    }

    Ok(content)
}

fn get_child_if_single_dir(path: &Path) -> Option<PathBuf> {
    let mut entries = path.read_dir().ok()?;
    let entry = entries.next()?.ok()?;
    let entry_path = entry.path();
    if entries.next().is_none() && entry_path.is_dir() {
        Some(entry_path)
    } else {
        None
    }
}

/// handles the alt_a key for explorer
/// it creates a prompt to put a filename, and creates that file
/// then it refreshes the picker
fn explorer_new_file(root: PathBuf) -> PickerCustomKeyCb<(PathBuf, bool)> {
    Box::new(move |cx, _path, _action| {
        let root = root.clone();

        cx.jobs.callback(async move {
            let call: Callback =
                Callback::EditorCompositor(Box::new(move |_editor, compositor| {
                    let prompt = Prompt::new(
                        format!("new file in {}: ", root.display()).into(),
                        None,
                        ui::completers::none,
                        move |cx, s, event| {
                            if event != PromptEvent::Validate || s.is_empty() {
                                return;
                            }

                            let root = root.clone();

                            let path = root.join(s);

                            if path.symlink_metadata().is_ok() {
                                cx.editor
                                    .set_error(format!("{} already exist", path.display()));
                                return;
                            }

                            let new_path = path.clone();

                            let is_dir = s.chars().last().is_some_and(std::path::is_separator);

                            if let Err(e) = cx.editor.create_path(&path, is_dir) {
                                cx.editor.set_error(format!("failed to create file: {}", e));
                                return;
                            }

                            cx.jobs.callback(async move {
                                let call: Callback = Callback::EditorCompositor(Box::new(
                                    move |editor, compositor| {
                                        if let Ok(picker) = file_explorer_with_initial_cursor(
                                            root,
                                            editor,
                                            |_, directory_content| {
                                                get_initial_cursor_position_of(
                                                    directory_content,
                                                    new_path.as_path(),
                                                )
                                            },
                                        ) {
                                            compositor.replace_top_or_push(
                                                picker::ID,
                                                overlay::overlaid(picker),
                                            );
                                        }
                                    },
                                ));
                                Ok(call)
                            });
                        },
                    );

                    compositor.push(Box::new(prompt));
                }));
            Ok(call)
        });
    })
}

/// handles the alt_r key for explorer
/// renames the file under cursor
/// then it refreshes the picker
fn explorer_rename() -> PickerCustomKeyCb<(PathBuf, bool)> {
    Box::new(move |cx, path, _action| {
        let path = match path {
            Some(p) => p,
            None => {
                cx.editor.set_error("no path to rename");
                return;
            }
        };

        if path.0.ends_with("..") {
            cx.editor.set_error("cannot rename ..");
            return;
        }

        let (old_path, is_dir) = path.clone();
        let path_clone = old_path.clone();

        let path_as_string = path_clone.to_string_lossy().into_owned();

        cx.jobs.callback(async move {
            let call: Callback = Callback::EditorCompositor(Box::new(move |editor, compositor| {
                let prompt = Prompt::new(
                    "rename: ".into(),
                    None,
                    ui::completers::none,
                    move |cx, s, event| {
                        if event != PromptEvent::Validate || s.is_empty() {
                            return;
                        }

                        // BUG: relative to the working directory, not to the explorer's as in
                        // `explorer_new_file`. Typing just a new name moves the file. See
                        // docs/assumptions/ui.md
                        let new_path = Path::new(s);

                        if new_path.symlink_metadata().is_ok()
                            && !same_file::is_same_file(&old_path, new_path).unwrap_or(false)
                        {
                            cx.editor.set_error("new location already exist");
                            return;
                        }

                        if let Some(new_path_directory) = new_path.parent() {
                            if !new_path_directory.is_dir() {
                                if let Err(e) = std::fs::create_dir_all(new_path_directory) {
                                    cx.editor.set_error(format!(
                                        "failed to create parent directories: {}",
                                        e
                                    ));
                                    return;
                                }
                            }
                        }

                        if let Err(e) = cx.editor.move_path(&old_path, new_path) {
                            cx.editor.set_error(format!("failed to move file: {}", e));
                            return;
                        }

                        // if renamed dir, refresh all docs under that dir
                        let new_path = canonicalize(new_path);
                        let old_path = canonicalize(&old_path);

                        if is_dir {
                            let moved = cx
                                .editor
                                .documents()
                                .filter_map(|doc| {
                                    let path = doc.path()?.strip_prefix(&old_path).ok()?;
                                    Some((doc.id(), new_path.join(path)))
                                })
                                .collect::<Vec<_>>();

                            for (id, path) in moved {
                                cx.editor.set_doc_path(id, &path);
                            }
                        }

                        let parent = new_path
                            .parent()
                            .map(Path::to_path_buf)
                            .unwrap_or(new_path.clone());

                        cx.jobs.callback(async move {
                            let call: Callback =
                                Callback::EditorCompositor(Box::new(move |editor, compositor| {
                                    if let Ok(picker) = file_explorer_with_initial_cursor(
                                        parent,
                                        editor,
                                        |_, directory_content| {
                                            get_initial_cursor_position_of(
                                                directory_content,
                                                &new_path,
                                            )
                                        },
                                    ) {
                                        compositor.replace_top_or_push(
                                            picker::ID,
                                            overlay::overlaid(picker),
                                        );
                                    }
                                }));
                            Ok(call)
                        });
                    },
                );

                let prompt = prompt.with_line(path_as_string, editor);

                compositor.push(Box::new(prompt));
            }));
            Ok(call)
        });
    })
}

/// alt-x deletes the current selected file
/// and refreshes the picker
fn explorer_delete_file(root: PathBuf) -> PickerCustomKeyCb<(PathBuf, bool)> {
    Box::new(move |cx, path, _action| {
        let path_to_delete = match path {
            Some(p) => p,
            None => {
                cx.editor.set_error("no path to delete");
                return;
            }
        };

        if path_to_delete.0.ends_with("..") {
            cx.editor.set_error("cannot delete ..");
            return;
        }

        let root = root.clone();
        let path_to_delete = path_to_delete.clone();
        cx.jobs.callback(async move {
            let call = Callback::EditorCompositor(Box::new(move |editor, compositor| {
                let file_or_dirname = match path_to_delete.0.file_name() {
                    Some(fname) => fname.display(),
                    None => {
                        editor.set_error(format!(
                            "could not get filename of {}",
                            path_to_delete.0.display()
                        ));
                        return;
                    }
                };

                let prompt = Prompt::new(
                    format!("delete {}? [y] ", file_or_dirname).into(),
                    None,
                    ui::completers::none,
                    move |cx, s, event| {
                        if event != PromptEvent::Validate || s.to_lowercase() != "y" {
                            return;
                        }

                        let deleted = canonicalize(&path_to_delete.0);
                        let affected: Vec<_> = cx
                            .editor
                            .documents()
                            .filter(|doc| doc.path().is_some_and(|p| p.starts_with(&deleted)))
                            .map(|doc| doc.id())
                            .collect();

                        if let Err(e) = cx.editor.delete_path(path_to_delete.0.as_path(), true) {
                            cx.editor.set_error(format!("failed to delete file: {}", e));
                            return;
                        }

                        let kept = affected.len();
                        if kept > 0 {
                            cx.editor.set_error(format!(
                                "{kept} buffer(s) still point at deleted paths"
                            ));
                        }

                        let root = root.clone();
                        cx.jobs.callback(async move {
                            let call: Callback =
                                Callback::EditorCompositor(Box::new(move |editor, compositor| {
                                    if let Ok(picker) = file_explorer(root, editor) {
                                        compositor.replace_top_or_push(
                                            picker::ID,
                                            overlay::overlaid(picker),
                                        );
                                    }
                                }));
                            Ok(call)
                        });
                    },
                );

                compositor.push(Box::new(prompt));
            }));
            Ok(call)
        })
    })
}

/// handles explorer alt minus
/// goes up a directory
/// refreshes the picker
fn explorer_directory_up(root: PathBuf) -> PickerCustomKeyCb<(PathBuf, bool)> {
    Box::new(move |cx, _path, _action| {
        let parent = match root.clone().parent() {
            Some(r) => r.to_path_buf(),
            None => {
                cx.editor.set_error("No more parent to go up");
                return;
            }
        };

        cx.jobs.callback(async move {
            let call: Callback = Callback::EditorCompositor(Box::new(move |editor, compositor| {
                if let Ok(picker) = file_explorer(parent, editor) {
                    compositor.replace_top_or_push(picker::ID, overlay::overlaid(picker));
                }
            }));
            Ok(call)
        });
    })
}

/// handles explorer alt dot
/// opens directory in current file location
/// refreshes the picker
fn explorer_focus_current() -> PickerCustomKeyCb<(PathBuf, bool)> {
    Box::new(move |cx, _path, _action| {
        let doc_dir = doc!(cx.editor)
            .path()
            .and_then(|path| path.parent().map(|path| path.to_path_buf()));

        let path = match doc_dir {
            Some(path) => path,
            None => {
                let cwd = helix_stdx::env::current_working_dir();
                if !cwd.exists() {
                    cx.editor.set_error(
                        "Current buffer has no parent and current working directory does not exist",
                    );
                    return;
                }
                cx.editor.set_status(
                "Current buffer has no parent, opening file explorer in current working directory",
            );
                cwd
            }
        };

        cx.jobs.callback(async move {
            let call: Callback = Callback::EditorCompositor(Box::new(move |editor, compositor| {
                if let Ok(picker) = file_explorer(path, editor) {
                    compositor.replace_top_or_push(picker::ID, overlay::overlaid(picker));
                }
            }));
            Ok(call)
        });
    })
}

pub mod completers {
    use super::Utf8PathBuf;
    use crate::ui::prompt::Completion;
    use helix_core::command_line::{self, Tokenizer};
    use helix_core::fuzzy::fuzzy_match;
    use helix_core::syntax::config::LanguageServerFeature;
    use helix_view::document::SCRATCH_BUFFER_NAME;
    use helix_view::theme;
    use helix_view::{editor::Config, Editor};
    use std::borrow::Cow;
    use std::collections::BTreeSet;
    use std::sync::LazyLock;
    use tui::text::Span;

    pub type Completer = fn(&Editor, &str) -> Vec<Completion>;

    pub fn none(_editor: &Editor, _input: &str) -> Vec<Completion> {
        Vec::new()
    }

    pub fn buffer(editor: &Editor, input: &str) -> Vec<Completion> {
        let names = editor.documents.values().map(|doc| {
            doc.relative_path()
                .map(|p| p.display().to_string().into())
                .unwrap_or_else(|| Cow::from(SCRATCH_BUFFER_NAME))
        });

        fuzzy_match(input, names, true)
            .into_iter()
            .map(|(name, _)| ((0..), name.into()))
            .collect()
    }

    pub fn theme(_editor: &Editor, input: &str) -> Vec<Completion> {
        let mut names = theme::Loader::read_names(&helix_loader::config_dir().join("themes"));
        for rt_dir in helix_loader::runtime_dirs() {
            names.extend(theme::Loader::read_names(&rt_dir.join("themes")));
        }
        names.push("default".into());
        names.push("base16_default".into());
        names.sort();
        names.dedup();

        fuzzy_match(input, names, false)
            .into_iter()
            .map(|(name, _)| ((0..), name.into()))
            .collect()
    }

    /// Recursive function to get all keys from this value and add them to vec
    fn get_keys(value: &serde_json::Value, vec: &mut Vec<String>, scope: Option<&str>) {
        if let Some(map) = value.as_object() {
            for (key, value) in map.iter() {
                let key = match scope {
                    Some(scope) => format!("{}.{}", scope, key),
                    None => key.clone(),
                };
                get_keys(value, vec, Some(&key));
                if !value.is_object() {
                    vec.push(key);
                }
            }
        }
    }

    /// Completes names of language servers which are running for the current document.
    pub fn active_language_servers(editor: &Editor, input: &str) -> Vec<Completion> {
        let language_servers = doc!(editor).language_servers().map(|ls| ls.name());

        fuzzy_match(input, language_servers, false)
            .into_iter()
            .map(|(name, _)| ((0..), Span::raw(name.to_string())))
            .collect()
    }

    /// Completes names of language servers which are configured for the language of the current
    /// document.
    pub fn configured_language_servers(editor: &Editor, input: &str) -> Vec<Completion> {
        let language_servers = doc!(editor)
            .language_config()
            .into_iter()
            .flat_map(|config| &config.language_servers)
            .map(|ls| ls.name.as_str());

        fuzzy_match(input, language_servers, false)
            .into_iter()
            .map(|(name, _)| ((0..), Span::raw(name.to_string())))
            .collect()
    }

    pub fn setting(_editor: &Editor, input: &str) -> Vec<Completion> {
        static KEYS: LazyLock<Vec<String>> = LazyLock::new(|| {
            let mut keys = Vec::new();
            let json = serde_json::json!(Config::default());
            get_keys(&json, &mut keys, None);
            keys
        });

        fuzzy_match(input, &*KEYS, false)
            .into_iter()
            .map(|(name, _)| ((0..), Span::raw(name)))
            .collect()
    }

    pub fn filename(editor: &Editor, input: &str) -> Vec<Completion> {
        filename_with_git_ignore(editor, input, true)
    }

    pub fn filename_with_git_ignore(
        editor: &Editor,
        input: &str,
        git_ignore: bool,
    ) -> Vec<Completion> {
        filename_impl(editor, input, git_ignore, |entry| {
            if entry.path().is_dir() {
                FileMatch::AcceptIncomplete
            } else {
                FileMatch::Accept
            }
        })
    }

    pub fn language(editor: &Editor, input: &str) -> Vec<Completion> {
        let text: String = "text".into();

        let loader = editor.syn_loader.load();
        let language_ids = loader
            .language_configs()
            .map(|config| &config.language_id)
            .chain(std::iter::once(&text));

        fuzzy_match(input, language_ids, false)
            .into_iter()
            .map(|(name, _)| ((0..), name.to_owned().into()))
            .collect()
    }

    pub fn lsp_workspace_command(editor: &Editor, input: &str) -> Vec<Completion> {
        let commands = doc!(editor)
            .language_servers_with_feature(LanguageServerFeature::WorkspaceCommand)
            .flat_map(|ls| {
                ls.capabilities()
                    .execute_command_provider
                    .iter()
                    .flat_map(|options| options.commands.iter())
            });

        fuzzy_match(input, commands, false)
            .into_iter()
            .map(|(name, _)| ((0..), name.to_owned().into()))
            .collect()
    }

    pub fn directory(editor: &Editor, input: &str) -> Vec<Completion> {
        directory_with_git_ignore(editor, input, true)
    }

    pub fn directory_with_git_ignore(
        editor: &Editor,
        input: &str,
        git_ignore: bool,
    ) -> Vec<Completion> {
        filename_impl(editor, input, git_ignore, |entry| {
            if entry.path().is_dir() {
                FileMatch::Accept
            } else {
                FileMatch::Reject
            }
        })
    }

    #[derive(Copy, Clone, PartialEq, Eq)]
    enum FileMatch {
        /// Entry should be ignored
        Reject,
        /// Entry is usable but can't be the end (for instance if the entry is a directory and we
        /// try to match a file)
        AcceptIncomplete,
        /// Entry is usable and can be the end of the match
        Accept,
    }

    // TODO: we could return an iter/lazy thing so it can fetch as many as it needs.
    fn filename_impl<F>(
        editor: &Editor,
        input: &str,
        git_ignore: bool,
        filter_fn: F,
    ) -> Vec<Completion>
    where
        F: Fn(&ignore::DirEntry) -> FileMatch,
    {
        // Rust's filename handling is really annoying.

        use ignore::WalkBuilder;
        use std::path::Path;

        let is_tilde = input == "~";
        let path = helix_stdx::path::expand_tilde(Path::new(input));

        let (dir, file_name) = if input.chars().last().is_some_and(std::path::is_separator) {
            (path, None)
        } else {
            let is_period = (input.ends_with((format!("{}.", std::path::MAIN_SEPARATOR)).as_str())
                && input.len() > 2)
                || input == ".";
            let file_name = if is_period {
                Some(String::from("."))
            } else {
                path.file_name()
                    .and_then(|file| file.to_str().map(|path| path.to_owned()))
            };

            let path = if is_period {
                path
            } else {
                match path.parent() {
                    Some(path) if !path.as_os_str().is_empty() => Cow::Borrowed(path),
                    // Path::new("h")'s parent is Some("")...
                    _ => Cow::Owned(helix_stdx::env::current_working_dir()),
                }
            };

            (path, file_name)
        };

        let end = input.len()..;

        // BUG: runs on the main loop for every typed character. Even with `max_depth(1)` it opens each
        // folder in `dir`, so one that is slow or waits for a permission freezes the editor. See
        // docs/assumptions/ui.md.
        let files = WalkBuilder::new(&dir)
            .hidden(false)
            .follow_links(false) // We're scanning over depth 1
            .git_ignore(git_ignore)
            .max_depth(Some(1))
            .build()
            .filter_map(|file| {
                file.ok().and_then(|entry| {
                    let fmatch = filter_fn(&entry);

                    if fmatch == FileMatch::Reject {
                        return None;
                    }

                    let path = entry.path();
                    let is_dir = path.is_dir();
                    let file_type = entry.file_type();
                    let is_symlink = file_type.is_some_and(|ft| ft.is_symlink());
                    let mut path = if is_tilde {
                        // if it's a single tilde an absolute path is displayed so that when `TAB` is pressed on
                        // one of the directories the tilde will be replaced with a valid path not with a relative
                        // home directory name.
                        // ~ -> <TAB> -> /home/user
                        // ~/ -> <TAB> -> ~/first_entry
                        path.to_path_buf()
                    } else {
                        path.strip_prefix(&dir).unwrap_or(path).to_path_buf()
                    };

                    if fmatch == FileMatch::AcceptIncomplete {
                        path.push("");
                    }

                    let path = path.into_os_string().into_string().ok()?;
                    Some(Utf8PathBuf {
                        path,
                        is_dir,
                        is_symlink,
                    })
                })
            }) // TODO: unwrap or skip
            .filter(|path| !path.path.is_empty());

        let directory_color = editor.theme.get("ui.text.directory");
        let symlink_color = editor.theme.get("ui.text.symlink");

        let style_from_file = |file: Utf8PathBuf| {
            if file.is_symlink {
                Span::styled(file.path, symlink_color)
            } else if file.is_dir {
                Span::styled(file.path, directory_color)
            } else {
                Span::raw(file.path)
            }
        };

        // if empty, return a list of dirs and files in current dir
        if let Some(file_name) = file_name {
            let range = (input.len().saturating_sub(file_name.len()))..;
            fuzzy_match(&file_name, files, true)
                .into_iter()
                .map(|(name, _)| (range.clone(), style_from_file(name)))
                .collect()

            // TODO: complete to longest common match
        } else {
            let mut files: Vec<_> = files
                .map(|file| (end.clone(), style_from_file(file)))
                .collect();
            files.sort_unstable_by(|(_, path1), (_, path2)| path1.content.cmp(&path2.content));
            files
        }
    }

    pub fn register(editor: &Editor, input: &str) -> Vec<Completion> {
        let iter = editor
            .registers
            .iter_preview()
            // Exclude special registers that shouldn't be written to
            .filter(|(ch, _)| !matches!(ch, '%' | '#' | '.'))
            .map(|(ch, _)| ch.to_string());

        fuzzy_match(input, iter, false)
            .into_iter()
            .map(|(name, _)| ((0..), name.into()))
            .collect()
    }

    pub fn program(_editor: &Editor, input: &str) -> Vec<Completion> {
        static PROGRAMS_IN_PATH: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
            // Go through the entire PATH and read all files into a set.
            let Some(path) = std::env::var_os("PATH") else {
                return Default::default();
            };

            std::env::split_paths(&path)
                .filter_map(|path| std::fs::read_dir(path).ok())
                .flatten()
                .filter_map(|res| {
                    let entry = res.ok()?;
                    let file_type = entry.file_type().ok()?;
                    if file_type.is_file() || file_type.is_symlink() {
                        entry.file_name().into_string().ok()
                    } else {
                        None
                    }
                })
                .collect()
        });

        fuzzy_match(input, PROGRAMS_IN_PATH.iter(), false)
            .into_iter()
            .map(|(name, _)| ((0..), name.clone().into()))
            .collect()
    }

    /// This expects input to be a raw string of arguments, because this is what Signature's raw_after does.
    pub fn repeating_filenames(editor: &Editor, input: &str) -> Vec<Completion> {
        let token = match Tokenizer::new(input, false).last() {
            Some(token) => token.unwrap(),
            None => return filename(editor, input),
        };

        let offset = token.content_start;

        let mut completions = filename(editor, &input[offset..]);
        for completion in completions.iter_mut() {
            completion.0.start += offset;
        }
        completions
    }

    pub fn shell(editor: &Editor, input: &str) -> Vec<Completion> {
        let (command, args, complete_command) = command_line::split(input);

        if complete_command {
            return program(editor, command);
        }

        let mut completions = repeating_filenames(editor, args);
        for completion in completions.iter_mut() {
            // + 1 for separator between `command` and `args`
            completion.0.start += command.len() + 1;
        }

        completions
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{create_dir, File};

    use super::*;

    #[test]
    fn test_get_child_if_single_dir() {
        let root = tempfile::tempdir().unwrap();

        assert_eq!(get_child_if_single_dir(root.path()), None);

        let dir = root.path().join("dir1");
        create_dir(&dir).unwrap();

        assert_eq!(get_child_if_single_dir(root.path()), Some(dir));

        let file = root.path().join("file");
        File::create(file).unwrap();

        assert_eq!(get_child_if_single_dir(root.path()), None);
    }
}

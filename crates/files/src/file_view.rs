//! One open file: loads it off the UI thread, shows it in the code editor,
//! tracks unsaved edits and saves on ⌘S. A toolbar shows where the file is
//! and toggles blame; a footer shows the cursor position and who last
//! changed the cursor's line.
//!
//! Files with more to show than their text get a viewer from `ph-preview`:
//! a text kind (Markdown, JSON, CSV…) switches between its source, its
//! preview and both side by side; media, documents and binaries are shown
//! by their viewer alone.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};

use gpui_kit::component::input::{
    Editor, EditorState, InputEvent, Position, Rope, RopeExt as _, TabSize, TextDecoration,
    TextDecorationCollection,
};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window, div,
};
use ph_ui::MenuButton as _;
use ph_ui::{EmptyState, Icons};

use crate::blame_view::{self, Blamed};
use crate::code_intel::{self, OpenLocation};
use crate::editing;
use crate::large::LargeFileView;
use crate::line_changes::{LineChange, line_changes};
use crate::{
    AskAboutSelection, CopyAsMarkdown, CopyFilePath, CopyFileRelativePath, CopyLinkToLines,
    CopyReference, ExplainSelection, FindBugsInSelection, FindReferences, RenameSymbol, RevealFile,
    RevealInFiles, ShowOutline, WhyIsThisHere, WriteTestsForSelection,
};

/// What the user wants to know about selected code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskIntent {
    Explain,
    FindBugs,
    WriteTests,
    /// Attach it and let the user type the question.
    Custom,
}

impl AskIntent {
    pub const ALL: [AskIntent; 4] = [
        AskIntent::Explain,
        AskIntent::FindBugs,
        AskIntent::WriteTests,
        AskIntent::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AskIntent::Explain => "Explain",
            AskIntent::FindBugs => "Find bugs",
            AskIntent::WriteTests => "Write tests",
            AskIntent::Custom => "Ask",
        }
    }

    /// Its name in a menu, where "Ask" alone would not say what happens.
    fn menu_label(self) -> &'static str {
        match self {
            AskIntent::Custom => "Add to the chat and ask your own question",
            other => other.label(),
        }
    }
}

/// Selected code to ask the agent about.
#[derive(Debug, Clone, PartialEq)]
pub struct Ask {
    pub relative: String,
    /// 1-based, inclusive.
    pub lines: (u32, u32),
    pub code: String,
    pub language: String,
    pub intent: AskIntent,
}

impl Ask {
    /// `src/app.py:10-14`.
    pub fn label(&self) -> String {
        if self.lines.0 == self.lines.1 {
            format!("{}:{}", self.relative, self.lines.0)
        } else {
            format!("{}:{}-{}", self.relative, self.lines.0, self.lines.1)
        }
    }

    /// The code as it is attached, fenced with its language.
    pub fn attachment_text(&self) -> String {
        format!(
            "`{}`:\n```{}\n{}\n```",
            self.label(),
            self.language,
            self.code.trim_end()
        )
    }

    /// The chat's title: `Explain src/app.py:10-14`.
    pub fn title(&self) -> String {
        format!("{} {}", self.intent.label(), self.label())
    }

    /// The prompt for the intent; `None` for a custom question. Each asks
    /// the agent to look at the code's context in the codebase first, and
    /// to keep the answer short.
    pub fn prompt(&self) -> Option<String> {
        let place = self.label();
        let context = "Before answering, look up what it calls and what calls it in this codebase, \
                       so the answer reflects how it is really used.";
        Some(match self.intent {
            AskIntent::Explain => format!(
                "Explain the attached code from `{place}`: what it does, why it is there, and how it fits \
                 into the codebase. {context} Be brief: a short summary, then the key points."
            ),
            AskIntent::FindBugs => format!(
                "Look for bugs and edge cases in the attached code from `{place}`. {context} List real \
                 problems with the line they are on and a fix for each; say so if it looks right. Do not edit files."
            ),
            AskIntent::WriteTests => format!(
                "Write tests for the attached code from `{place}`, following the project's existing test \
                 conventions and framework. {context} Cover normal cases, edges and failures."
            ),
            AskIntent::Custom => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub enum FileViewEvent {
    Ask(Ask),
    /// Say why this 1-based line of the file is there.
    Why(u32),
    /// Show this HTML file in the workspace's browser.
    OpenInBrowser(PathBuf),
    /// Edit this picture or video in Studio.
    EditMedia(PathBuf),
    /// Select this file in the Files tree.
    RevealInTree,
    /// The cursor jumped far (to a definition, a line): it was on this
    /// 0-based line, for Back.
    Jumped(u32),
    /// Install this language server: run its install command where the
    /// user sees it run.
    InstallServer {
        name: &'static str,
        command: &'static str,
    },
}

/// Whether the editor offers *Why Is This Here?*: where the build has
/// explanations of changes (this crate does not know the brand's features;
/// whoever shows editors says so once).
static EXPLAINS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says whether editors offer *Why Is This Here?* (see [`EXPLAINS`]).
pub fn set_explains(explains: bool) {
    EXPLAINS.store(explains, std::sync::atomic::Ordering::Relaxed);
}

/// A cursor move of at least this many lines counts as a jump for Back.
const JUMP_LINES: u32 = 10;

/// The view last picked for each kind of file, so the next one opens the
/// same way (for this run of the app).
static LAST_VIEWS: LazyLock<Mutex<HashMap<Kind, View>>> = LazyLock::new(Mutex::default);

/// How long the preview waits after typing stops before it follows.
const PREVIEW_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

/// How long auto save waits after typing stops (VS Code's default).
const AUTO_SAVE_PAUSE: std::time::Duration = std::time::Duration::from_millis(1000);

impl gpui_kit::EventEmitter<FileViewEvent> for FileView {}
use ph_lsp::{Binding, LspEvent, LspManager};
use ph_preview::{FilePreview, Kind, PreviewEvent, TextPreview, View};

use crate::SaveFile;

/// Files bigger than this open in the read-only large-file viewer instead of
/// the editor, so a stray log or dump cannot stall the UI.
const MAX_EDITABLE_BYTES: u64 = 4 * 1024 * 1024;
/// How much of a file is sniffed for NUL bytes to decide it is binary.
const BINARY_SNIFF_BYTES: usize = 8 * 1024;

pub const FILE_VIEW_CONTEXT: &str = "FileView";

#[derive(Debug, Clone, PartialEq)]
enum Content {
    Loading,
    Text,
    Binary,
    /// Over the editor's limit: shown by the large-file viewer.
    TooLarge(u64),
    Large(Entity<LargeFileView>),
    /// Shown by its viewer: media, documents, binaries.
    Media(Entity<FilePreview>),
    Failed(SharedString),
}

pub struct FileView {
    relative: SharedString,
    root: PathBuf,
    absolute: PathBuf,
    /// Blame for the saved file, read when first asked for.
    blame: Option<Rc<Blamed>>,
    show_blame: bool,
    blame_error: Option<SharedString>,
    _blame: Option<Task<()>>,
    /// The project's language servers, and how to open another file.
    lsp: Option<Entity<LspManager>>,
    /// The folder's declarations, shared with its other open files: go to
    /// definition, the outline and references without a language server.
    index: std::sync::Arc<crate::code_index::CodeIndex>,
    open_location: Option<OpenLocation>,
    /// Errors and warnings from the language server.
    problems: (usize, usize),
    /// The diagnostics' underlines.
    squiggles: Option<TextDecorationCollection>,
    _sync: Option<Task<()>>,
    _intel: Option<Task<()>>,
    editor: Entity<EditorState>,
    content: Content,
    /// The text differs from `saved`.
    dirty: bool,
    /// The cursor's line as last seen, to notice jumps.
    cursor_line: Option<u32>,
    /// ⌘D's progress: the selection it started from and the last place it
    /// added (forgotten when the text changes).
    occurrences: Option<(std::ops::Range<usize>, std::ops::Range<usize>)>,
    /// The text as it is on disk (as last read or saved): undoing back to
    /// it leaves nothing unsaved. A rope, so keeping it costs no copy.
    saved: Rope,
    /// The file as Git has it staged (`None`: not tracked), and the lines
    /// that differ from it, marked beside the line numbers.
    git_base: Option<std::sync::Arc<str>>,
    line_marks: Rc<Vec<(usize, LineChange)>>,
    _git_base: Option<Task<()>>,
    _marks: Option<Task<()>>,
    /// The text came back from changes kept after a crash or quit
    /// ([`crate::unsaved`]), not from the file.
    restored: bool,
    /// The file is not UTF-8: it is shown read-only, as saving the text
    /// would replace every byte that is not.
    not_utf8: bool,
    /// Whether the system's default app may open the file, found once: it
    /// reads the file's permissions, and is asked on every draw.
    opens_safely: std::cell::OnceCell<bool>,
    /// Why the last save failed; the text stays, to save again.
    save_error: Option<SharedString>,
    /// The file as last read or written here (change time, length): a save
    /// over a file changed since (by an agent, another editor) stops once
    /// and says so.
    disk: Option<(std::time::SystemTime, u64)>,
    /// Keeps the unsaved text a second after the last change.
    _keep: Option<Task<()>>,
    /// The wait before an auto save (see [`Self::schedule_auto_save`]).
    _auto_save: Option<Task<()>>,
    /// Saves begun and not yet done, and what tells the next one that the
    /// last is (see [`Self::write`]).
    saves_under_way: usize,
    last_save: Option<smol::channel::Receiver<()>>,
    /// An auto save came due while a save was under way.
    auto_save_due: bool,
    /// The file being read again (the newest read only).
    _load: Option<Task<()>>,
    /// Line to reveal once loading finishes (0-based).
    pending_line: Option<u32>,
    /// How Files names the file (its folder's name first in a multi-folder
    /// workspace); defaults to `relative`.
    label: SharedString,
    /// Shown in a project: there is a chat to ask about code, Git for blame,
    /// and a path worth a breadcrumb. A lone file's window has none of them.
    asks: bool,
    /// What the file is, and how a text kind is shown now.
    kind: Kind,
    view: View,
    /// The rendered side of a text kind, made when first shown.
    preview: Option<Entity<TextPreview>>,
    _preview_sync: Option<Task<()>>,
    _preview_events: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
    /// The file's footer offers to install its language's server (see
    /// `server_offer`).
    server_offered: bool,
    /// Looks for the server being installed, to start it once it is there.
    _server_wait: Option<Task<()>>,
    /// Find and replace in the file (⌘F).
    find: Entity<crate::find_bar::FindBar>,
}

impl FileView {
    pub fn new(
        root: &std::path::Path,
        relative: &str,
        lsp: Option<Entity<LspManager>>,
        open_location: Option<OpenLocation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let language = language_for(relative);
        let kind = Kind::of(std::path::Path::new(relative));
        let view = LAST_VIEWS
            .lock()
            .ok()
            .and_then(|views| views.get(&kind).copied())
            .or_else(|| kind.views().first().copied())
            .unwrap_or(View::Source);
        let options = ph_theme::preferences::preferences(cx).editor;
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx);
            // Colours each keystroke's line rather than the whole file.
            editor.set_highlighter_factory(crate::highlight::factory(), cx);
            editor
                // ⌘F is this view's (`find_bar`), not the editor's own panel.
                .searchable(false)
                .language(language)
                .line_number(options.line_numbers)
                .soft_wrap(options.soft_wrap)
                .folding(options.folding)
                .indent_guides(options.indent_guides)
                .tab_size(TabSize {
                    tab_size: options.tab_size,
                    hard_tabs: false,
                })
        });
        // Find and replace: a row over the editor, open or not.
        let find = cx.new(|cx| crate::find_bar::FindBar::new(editor.clone(), window, cx));
        let find_shown = cx.observe(&find, |_, _, cx| cx.notify());
        // Follow changes made in Settings while the file is open.
        let preferences =
            cx.observe_global_in::<ph_theme::Preferences>(window, |this, window, cx| {
                let options = ph_theme::preferences::preferences(cx).editor;
                this.editor.update(cx, |editor, cx| {
                    editor.set_line_number(options.line_numbers, window, cx);
                    editor.set_soft_wrap(options.soft_wrap, window, cx);
                    editor.set_folding(options.folding, window, cx);
                    editor.set_indent_guides(options.indent_guides, window, cx);
                    editor.set_tab_size(
                        TabSize {
                            tab_size: options.tab_size,
                            hard_tabs: false,
                        },
                        cx,
                    );
                });
            });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.text_changed(cx);
                    this.schedule_sync(cx);
                    this.schedule_preview(cx);
                    this.schedule_auto_save(window, cx);
                }
            },
        );
        // Auto save "when leaving the editor".
        let editor_focus = gpui_kit::Focusable::focus_handle(editor.read(cx), cx);
        let blur = cx.on_blur(&editor_focus, window, |this: &mut Self, window, cx| {
            if this.auto_save(cx) == ph_theme::AutoSave::OnFocusLoss {
                this.save_by_itself(window, cx);
            }
        });
        // The footer follows the cursor; far jumps are remembered for Back.
        let cursor = cx.observe(&editor, |this: &mut Self, editor, cx| {
            let line = editor.read(cx).cursor_position().line;
            if let Some(last) = this.cursor_line.replace(line)
                && last.abs_diff(line) >= JUMP_LINES
                && this.content == Content::Text
            {
                cx.emit(FileViewEvent::Jumped(last));
            }
            cx.notify();
        });
        let mut view = Self {
            relative: relative.to_string().into(),
            root: root.to_path_buf(),
            // With the system's separator throughout: the path is copied,
            // shown and handed to the file manager.
            absolute: ph_ui::platform::native_path(&root.join(relative)),
            blame: None,
            show_blame: false,
            blame_error: None,
            _blame: None,
            editor,
            content: Content::Loading,
            dirty: false,
            occurrences: None,
            cursor_line: None,
            saved: Rope::new(),
            git_base: None,
            line_marks: Rc::default(),
            _git_base: None,
            _marks: None,
            restored: false,
            not_utf8: false,
            opens_safely: std::cell::OnceCell::new(),
            save_error: None,
            disk: None,
            _keep: None,
            _auto_save: None,
            saves_under_way: 0,
            last_save: None,
            auto_save_due: false,
            _load: None,
            pending_line: None,
            asks: true,
            kind,
            view,
            preview: None,
            _preview_sync: None,
            _preview_events: None,
            label: SharedString::default(),
            _subscriptions: vec![subscription, preferences, cursor, blur, find_shown],
            find,
            server_offered: false,
            _server_wait: None,
            lsp: None,
            index: crate::code_index::CodeIndex::for_root(root),
            open_location,
            problems: (0, 0),
            squiggles: None,
            _sync: None,
            _intel: None,
        };
        // Closing the file or the window keeps unsaved text right away (the
        // timer may not have fired yet).
        cx.on_release(|this, cx| {
            if this.dirty && this.content == Content::Text {
                let text = this.editor.read(cx).value().to_string();
                if let Err(err) = crate::unsaved::keep(&this.absolute, &text) {
                    tracing::warn!("keeping unsaved changes failed: {err}");
                }
            }
        })
        .detach();
        if let Some(lsp) = lsp {
            let diagnostics =
                cx.subscribe(
                    &lsp,
                    |this: &mut Self, _, event: &LspEvent, cx| match event {
                        LspEvent::Diagnostics(path) if *path == this.absolute => {
                            this.show_diagnostics(cx)
                        }
                        LspEvent::Status => cx.notify(),
                        _ => {}
                    },
                );
            view._subscriptions.push(diagnostics);
            view.lsp = Some(lsp);
        }
        view.load(window, cx);
        view
    }

    /// Opens the file on its language server and hooks up hover, go to
    /// definition and completion. Without one, go to definition still
    /// works from the workspace's symbol index.
    fn attach_lsp(&mut self, text: &str, cx: &mut Context<Self>) {
        let lsp = self.lsp.clone().filter(|lsp| {
            lsp.update(cx, |lsp, cx| lsp.open(&self.absolute, text, cx));
            lsp.read(cx).is_open(&self.absolute)
        });
        // No server for its language is installed: the first such file of
        // the language offers to install it (once; see `server_offer`).
        self.server_offered = lsp.is_none()
            && self.lsp.is_some()
            && self
                .missing_server()
                .is_some_and(|(name, _)| crate::server_offer::claim(name, &self.absolute));
        let (here, open) = (self.absolute.clone(), self.open_location.clone());
        // The folder's index is read ahead, off the UI thread, so the first
        // Ctrl+click does not wait for it.
        let index = self.index.clone();
        cx.background_spawn(async move { index.warm() }).detach();
        let binding = lsp.map(|lsp| Binding {
            manager: lsp.downgrade(),
            path: here.clone(),
        });
        let definitions = Rc::new(crate::code_intel::Definitions {
            server: binding.clone(),
            index: self.index.clone(),
            root: self.root.clone(),
            here: here.clone(),
        });
        self.editor.update(cx, |editor, cx| {
            let hooks = editor.lsp_mut();
            hooks.definition_provider = Some(definitions);
            if let Some(binding) = binding.map(Rc::new) {
                hooks.hover_provider = Some(binding.clone());
                hooks.completion_provider = Some(binding);
            }
            // A definition in another file opens it there.
            hooks.show_document = Some(Rc::new(move |params, window, cx| {
                let Some(path) = ph_lsp::uri::to_path(&params.uri) else {
                    return false;
                };
                if path == here {
                    return false;
                }
                let line = params.selection.map(|range| range.start.line).unwrap_or(0);
                match &open {
                    Some(open) => {
                        open(path, line, window, cx);
                        true
                    }
                    None => false,
                }
            }));
            editor.refresh(cx);
        });
    }

    /// Tells the language server about edits, once typing pauses.
    fn schedule_sync(&mut self, cx: &mut Context<Self>) {
        if self.lsp.is_none() {
            return;
        }
        self._sync = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            _ = this.update(cx, |this, cx| {
                let text = this.editor.read(cx).value().to_string();
                if let Some(lsp) = this.lsp.clone() {
                    lsp.update(cx, |lsp, cx| lsp.change(&this.absolute, &text, cx));
                }
            });
        }));
    }

    fn show_diagnostics(&mut self, cx: &mut Context<Self>) {
        let Some(lsp) = &self.lsp else { return };
        let diagnostics: Vec<lsp_types::Diagnostic> =
            lsp.read(cx).diagnostics(&self.absolute).to_vec();
        self.problems = (
            diagnostics
                .iter()
                .filter(|d| d.severity == Some(lsp_types::DiagnosticSeverity::ERROR))
                .count(),
            diagnostics
                .iter()
                .filter(|d| d.severity == Some(lsp_types::DiagnosticSeverity::WARNING))
                .count(),
        );
        // Wavy underlines, as text decorations the editor keeps in place
        // while the user types (until the server sends fresh ones).
        let (error, warning, info) = (cx.theme().danger, cx.theme().warning, cx.theme().info);
        self.editor.update(cx, |editor, cx| {
            let text = editor.text().clone();
            let decorations: Vec<TextDecoration> = diagnostics
                .iter()
                .filter_map(|diagnostic| {
                    let range = ph_lsp::position::range_to_editor(&text, diagnostic.range);
                    let start = text.position_to_offset(&range.start);
                    let end = text
                        .position_to_offset(&range.end)
                        .max(start + 1)
                        .min(text.len());
                    let color = match diagnostic.severity {
                        Some(lsp_types::DiagnosticSeverity::ERROR) => error,
                        Some(lsp_types::DiagnosticSeverity::WARNING) => warning,
                        _ => info,
                    };
                    let tagged = |tag| {
                        diagnostic
                            .tags
                            .as_ref()
                            .is_some_and(|tags| tags.contains(&tag))
                    };
                    // As in VS Code: unused code is faded and deprecated
                    // code struck through; a hint about either has no
                    // squiggle of its own.
                    let unused = tagged(lsp_types::DiagnosticTag::UNNECESSARY);
                    let deprecated = tagged(lsp_types::DiagnosticTag::DEPRECATED);
                    let quiet = (unused || deprecated)
                        && matches!(
                            diagnostic.severity,
                            Some(lsp_types::DiagnosticSeverity::HINT) | None
                        );
                    (start < end).then(|| {
                        TextDecoration::new(
                            start..end,
                            gpui_kit::HighlightStyle {
                                underline: (!quiet).then_some(gpui_kit::UnderlineStyle {
                                    color: Some(color),
                                    thickness: gpui_kit::px(1.),
                                    wavy: true,
                                }),
                                fade_out: unused.then_some(0.45),
                                strikethrough: deprecated.then_some(gpui_kit::StrikethroughStyle {
                                    thickness: gpui_kit::px(1.),
                                    color: None,
                                }),
                                ..Default::default()
                            },
                        )
                    })
                })
                .collect();
            if let Some(set) = editor.diagnostics_mut() {
                set.reset(&text);
                set.extend(diagnostics.clone());
            }
            match &self.squiggles {
                Some(collection) => collection.set(decorations, cx),
                None => {
                    self.squiggles = Some(editor.create_decorations_collection(decorations, cx))
                }
            }
            editor.refresh(cx);
        });
        cx.notify();
    }

    fn cursor_position(&self, cx: &gpui_kit::App) -> lsp_types::TextDocumentPositionParams {
        lsp_types::TextDocumentPositionParams {
            text_document: lsp_types::TextDocumentIdentifier {
                uri: ph_lsp::uri::from_path(&self.absolute)
                    .unwrap_or_else(|| "file:///".parse().expect("valid uri")),
            },
            position: {
                let editor = self.editor.read(cx);
                let text = editor.text().clone();
                ph_lsp::position::to_server(&text, editor.cursor_position())
            },
        }
    }

    /// For a file shown without a project: no asking, no blame, and no
    /// toolbar (its window's title says what it is).
    pub fn standalone(&mut self) {
        self.asks = false;
    }

    fn ask_about_selection(
        &mut self,
        _: &AskAboutSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask(AskIntent::Custom, cx);
    }

    fn explain_selection(&mut self, _: &ExplainSelection, _: &mut Window, cx: &mut Context<Self>) {
        self.ask(AskIntent::Explain, cx);
    }

    fn find_bugs_in_selection(
        &mut self,
        _: &FindBugsInSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask(AskIntent::FindBugs, cx);
    }

    fn write_tests_for_selection(
        &mut self,
        _: &WriteTestsForSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask(AskIntent::WriteTests, cx);
    }

    /// Asks why the line at the cursor is there (the first line of a
    /// selection).
    fn why_is_this_here(&mut self, _: &WhyIsThisHere, _: &mut Window, cx: &mut Context<Self>) {
        if !self.asks || !EXPLAINS.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let editor = self.editor.read(cx);
        let text = editor.value();
        let start = editor.selected_range().start.min(text.len());
        let rope = gpui_kit::component::input::Rope::from(text.as_ref());
        let line = rope.offset_to_position(start).line + 1;
        cx.emit(FileViewEvent::Why(line));
    }

    /// Sends the selection (or the cursor's line) to the chat.
    pub fn ask(&mut self, intent: AskIntent, cx: &mut Context<Self>) {
        if !self.asks {
            return;
        }
        let Some((code, lines)) = self.selection(cx) else {
            return;
        };
        cx.emit(FileViewEvent::Ask(Ask {
            relative: self.relative_path().to_string(),
            lines,
            code,
            language: language_for(&self.relative),
            intent,
        }));
    }

    /// The selected text and its lines (1-based), or the cursor's line
    /// without a selection; `None` when that is blank.
    fn selection(&self, cx: &gpui_kit::App) -> Option<(String, (u32, u32))> {
        let editor = self.editor.read(cx);
        let text = editor.value();
        let mut range = editor.selected_range();
        let rope = gpui_kit::component::input::Rope::from(text.as_ref());
        if range.is_empty() {
            let line = rope.offset_to_position(range.start).line as usize;
            range = rope.line_start_offset(line)..rope.line_end_offset(line);
        }
        let range = range.start.min(text.len())..range.end.min(text.len());
        let code = text[range.clone()].to_string();
        if code.trim().is_empty() {
            return None;
        }
        let start = rope.offset_to_position(range.start).line + 1;
        let end = rope
            .offset_to_position(range.end.saturating_sub(1).max(range.start))
            .line
            + 1;
        Some((code, (start, end)))
    }

    /// `src/app.rs:10-14` for the selected lines.
    fn reference(&self, cx: &gpui_kit::App) -> Option<String> {
        let (_, (start, end)) = self.selection(cx)?;
        let path = self.relative_path();
        Some(if start == end {
            format!("{path}:{start}")
        } else {
            format!("{path}:{start}-{end}")
        })
    }

    fn copy_as_markdown(&mut self, _: &CopyAsMarkdown, _: &mut Window, cx: &mut Context<Self>) {
        let (Some((code, _)), Some(reference)) = (self.selection(cx), self.reference(cx)) else {
            return;
        };
        let text = format!(
            "`{reference}`\n```{}\n{}\n```\n",
            language_for(&self.relative),
            code.trim_end_matches('\n')
        );
        ph_ui::copy_with_toast(text, "as Markdown", cx);
    }

    fn copy_reference(&mut self, _: &CopyReference, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(reference) = self.reference(cx) {
            ph_ui::copy_with_toast(reference, "the reference", cx);
        }
    }

    /// A link to the selected lines on GitHub (or GitLab), at the commit
    /// checked out.
    fn copy_link_to_lines(
        &mut self,
        _: &CopyLinkToLines,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::component::notification::Notification;
        let Some((_, (start, end))) = self.selection(cx) else {
            return;
        };
        let (root, relative) = (self.root.clone(), self.relative.to_string());
        let find = cx.background_spawn(async move {
            let repo = ph_git::remote::hosted_repo(&root)?;
            // The folder may sit below the repository's top.
            let prefix = ph_git::git(&root, &["rev-parse", "--show-prefix"]).ok()?;
            let commit = ph_git::git(&root, &["rev-parse", "HEAD"]).ok()?;
            let path = format!("{}{relative}", prefix.trim());
            Some(line_link(&repo, commit.trim(), &path, start, end))
        });
        cx.spawn_in(window, async move |_, cx| {
            let link = find.await;
            _ = cx.update(|window, cx| match link {
                Some(link) => ph_ui::copy_with_toast(link, "the link", cx),
                None => window.push_notification(
                    Notification::info("This file is not in a repository on GitHub or GitLab."),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// Where the name under the cursor is used: the language server's
    /// answer, or else every whole-word use of it in the folder.
    fn find_references(&mut self, _: &FindReferences, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open_location.clone() else {
            return;
        };
        let word = {
            let editor = self.editor.read(cx);
            code_intel::word_in_rope(editor.text(), editor.cursor()).map(|(word, _)| word)
        };
        let Some(word) = word else {
            use gpui_kit::component::WindowExt as _;
            use gpui_kit::component::notification::Notification;
            window.push_notification(Notification::warning("No name under the cursor."), cx);
            return;
        };
        let request = self.lsp.clone().map(|lsp| {
            let params = lsp_types::ReferenceParams {
                text_document_position: self.cursor_position(cx),
                context: lsp_types::ReferenceContext {
                    include_declaration: true,
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            };
            lsp.update(cx, |lsp, cx| {
                lsp.request::<lsp_types::request::References>(&self.absolute, params, cx)
            })
        });
        let root = self.root.clone();
        self._intel = Some(cx.spawn_in(window, async move |_, cx| {
            let locations = match request {
                Some(request) => request.await.ok().flatten().unwrap_or_default(),
                None => Vec::new(),
            };
            let (search_root, name) = (root.clone(), word.clone());
            let places = cx
                .background_spawn(async move {
                    if !locations.is_empty() {
                        return code_intel::places(&locations);
                    }
                    let stop = std::sync::atomic::AtomicBool::new(false);
                    crate::search::search_word(&search_root, &name, &stop)
                        .map(|found| {
                            found
                                .matches
                                .into_iter()
                                .map(|hit| code_intel::Place {
                                    path: search_root.join(&hit.path),
                                    line: hit.line.saturating_sub(1) as u32,
                                    preview: hit.text.trim().to_string(),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .await;
            _ = cx.update(|window, cx| {
                code_intel::open_places(
                    format!("References to {word} ({})", places.len()),
                    &root,
                    places,
                    open,
                    window,
                    cx,
                )
            });
        }));
    }

    fn show_outline(&mut self, _: &ShowOutline, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open_location.clone() else {
            return;
        };
        let Some(lsp) = self
            .lsp
            .clone()
            .filter(|lsp| lsp.read(cx).is_open(&self.absolute))
        else {
            // Without a language server: the declarations in the text.
            let text = self.editor.read(cx).text().to_string();
            let name: std::sync::Arc<str> = self.relative.as_ref().into();
            let extension = std::path::Path::new(self.relative.as_ref())
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_string();
            let symbols = code_intel::outline_from_symbols(crate::symbols::scan_text(
                &name, &extension, &text,
            ));
            code_intel::open_outline(self.absolute.clone(), symbols, open, window, cx);
            return;
        };
        let params = lsp_types::DocumentSymbolParams {
            text_document: self.cursor_position(cx).text_document,
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let request = lsp.update(cx, |lsp, cx| {
            lsp.request::<lsp_types::request::DocumentSymbolRequest>(&self.absolute, params, cx)
        });
        let path = self.absolute.clone();
        self._intel = Some(cx.spawn_in(window, async move |_, cx| {
            let Some(response) = request.await.ok().flatten() else {
                return;
            };
            _ = cx.update(|window, cx| {
                code_intel::open_outline(path, code_intel::outline(response), open, window, cx)
            });
        }));
    }

    fn rename_symbol(&mut self, _: &RenameSymbol, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lsp) = self.lsp.clone() else { return };
        let position = self.cursor_position(cx);
        let editor = self.editor.read(cx);
        let current = word_at(&editor.value(), editor.cursor());
        let view = cx.weak_entity();
        let rename = Rc::new(
            move |name: String, window: &mut Window, cx: &mut gpui_kit::App| {
                let params = lsp_types::RenameParams {
                    text_document_position: position.clone(),
                    new_name: name,
                    work_done_progress_params: Default::default(),
                };
                _ = view.update(cx, |this, cx| {
                    let request = lsp.update(cx, |lsp, cx| {
                        lsp.request::<lsp_types::request::Rename>(&this.absolute, params, cx)
                    });
                    this._intel = Some(cx.spawn_in(window, async move |this, cx| {
                        let result = request.await;
                        let Ok(Some((edit, path, text))) = this
                            .update_in(cx, |this, window, cx| this.rename_edit(result, window, cx))
                        else {
                            return;
                        };
                        // The other files are read and written off the UI
                        // thread: a rename can touch many, on a slow disk.
                        let before = text.clone();
                        let applied = cx
                            .background_spawn(
                                async move { code_intel::apply_edit(edit, &path, &text) },
                            )
                            .await;
                        _ = this.update_in(cx, |this, window, cx| {
                            this.apply_rename(applied, &before, window, cx)
                        });
                    }));
                });
            },
        );
        code_intel::ask_new_name(current, rename, window, cx);
    }

    /// The server's answer to a rename with what applying it needs, or
    /// `None` after telling the user there is nothing to apply.
    fn rename_edit(
        &mut self,
        result: anyhow::Result<Option<lsp_types::WorkspaceEdit>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(lsp_types::WorkspaceEdit, PathBuf, Rope)> {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::component::notification::Notification;
        match result {
            Ok(Some(edit)) => Some((
                edit,
                self.absolute.clone(),
                self.editor.read(cx).text().clone(),
            )),
            Ok(None) => {
                window.push_notification(Notification::warning("Nothing to rename here."), cx);
                None
            }
            Err(err) => {
                window.push_notification(Notification::error(format!("{err:#}")), cx);
                None
            }
        }
    }

    fn apply_rename(
        &mut self,
        applied: anyhow::Result<(Option<String>, usize)>,
        before: &Rope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::component::notification::Notification;
        match applied {
            Ok((own, files)) => {
                // Typed into while the other files were written: the new
                // text was made from the old one and would drop the typing.
                let typed = {
                    let text = self.editor.read(cx).text();
                    text.len() != before.len() || text != before
                };
                if own.is_some() && typed {
                    window.push_notification(
                        Notification::warning(format!(
                            "Renamed in the other files; {} changed meanwhile, so rename in it again.",
                            self.relative
                        )),
                        cx,
                    );
                    cx.notify();
                    return;
                }
                if let Some(own) = own {
                    // As an edit: the other files are already on disk, so
                    // this one has to show as unsaved, reach the language
                    // server and be kept or saved like typed text.
                    self.replace_text(own, window, cx);
                }
                window.push_notification(
                    Notification::success(format!(
                        "Renamed in {files} file{}",
                        if files == 1 { "" } else { "s" }
                    )),
                    cx,
                );
            }
            Err(err) => window.push_notification(Notification::error(format!("{err:#}")), cx),
        }
        cx.notify();
    }

    /// Names the file as Files does in a multi-folder workspace.
    pub fn set_label(&mut self, label: String) {
        self.label = label.into();
    }

    /// The file's path as Files names it.
    /// The file's full path.
    pub fn absolute_path(&self) -> &std::path::Path {
        &self.absolute
    }

    pub fn relative_path(&self) -> &SharedString {
        if !self.label.is_empty() {
            return &self.label;
        }
        &self.relative
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The cursor's 0-based line.
    pub fn cursor_line(&self, cx: &gpui_kit::App) -> u32 {
        self.editor.read(cx).cursor_position().line
    }

    /// Whether the text still differs from the file after a change: typing
    /// and undoing back to the saved text leaves nothing unsaved, as in VS
    /// Code. Ropes of different lengths differ at once; equal lengths are
    /// compared chunk by chunk.
    fn text_changed(&mut self, cx: &mut Context<Self>) {
        self.occurrences = None;
        self.schedule_line_marks(cx);
        let dirty = {
            let text = self.editor.read(cx).text();
            text.len() != self.saved.len() || *text != self.saved
        };
        if dirty {
            self.schedule_keep(cx);
        } else if self.dirty || self._keep.is_some() {
            // Nothing to keep for a crash any more.
            self._keep = None;
            let path = self.absolute.clone();
            cx.background_spawn(async move { crate::unsaved::forget(&path) })
                .detach();
        }
        if dirty != self.dirty {
            self.dirty = dirty;
            cx.notify();
        }
    }

    /// Re-reads the file from disk unless the user has unsaved edits, which
    /// always win over a change made underneath (e.g. by an agent).
    pub fn reload_if_clean(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty {
            self.load(window, cx);
        }
    }

    /// Reads the file again if it is another on disk than the one read (its
    /// time or length changed) and has no unsaved edits: for changes the
    /// watcher may not have reported.
    pub fn reload_if_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty || self.content != Content::Text {
            return;
        }
        let (path, read) = (self.absolute.clone(), self.disk);
        let stamp = cx.background_spawn(async move { disk_stamp(&path) });
        cx.spawn_in(window, async move |this, cx| {
            let now = stamp.await;
            _ = this.update_in(cx, |this, window, cx| {
                // Gone or unreadable: what is shown stays.
                if now.is_some() && now != read && this.disk == read {
                    this.reload_if_clean(window, cx);
                }
            });
        })
        .detach();
    }

    /// Moves the cursor to `line` (0-based), now or once the file has loaded.
    pub fn go_to_line(&mut self, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        if self.content == Content::Loading {
            self.pending_line = Some(line);
            return;
        }
        // A move the caller asked for is not a jump of the user's: whoever
        // asks keeps the place left for Back. The cursor is only seen to
        // have moved after this returns, when it would count as one.
        let last = self.editor.read(cx).text().lines_len().saturating_sub(1) as u32;
        self.cursor_line = Some(line.min(last));
        self.editor.update(cx, |editor, cx| {
            editor.set_cursor_position(Position { line, character: 0 }, window, cx);
            center_line(editor, line, cx);
        });
    }

    /// Shows or hides blame, reading it the first time.
    pub fn toggle_blame(&mut self, cx: &mut Context<Self>) {
        self.show_blame = !self.show_blame;
        if self.show_blame && self.blame.is_none() {
            self.load_blame(cx);
        }
        cx.notify();
    }

    fn load_blame(&mut self, cx: &mut Context<Self>) {
        let (root, relative, absolute) = (
            self.root.clone(),
            self.relative.to_string(),
            self.absolute.clone(),
        );
        let read = cx.background_spawn(async move {
            let blame = ph_git::blame::blame(&root, &relative)?;
            let text = std::fs::read_to_string(&absolute)?;
            let lines = text
                .lines()
                .map(|line| SharedString::from(line.to_string()))
                .collect();
            anyhow::Ok(Blamed { lines, blame })
        });
        self._blame = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            _ = this.update(cx, |this, cx| {
                match result {
                    Ok(blamed) => {
                        this.blame = Some(Rc::new(blamed));
                        this.blame_error = None;
                    }
                    Err(err) => {
                        this.blame_error = Some(format!("No blame: {err:#}").into());
                        this.show_blame = false;
                    }
                }
                cx.notify();
            });
        }));
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A large file reads on from where it was (a growing log).
        if let Content::Large(view) = &self.content {
            view.update(cx, |view, cx| view.refresh(cx));
            return;
        }
        // A viewer reads the file itself.
        if let Content::Media(view) = &self.content {
            view.update(cx, |view, cx| view.reload(window, cx));
            return;
        }
        if !self.kind.is_text() {
            self.show_media(self.kind, window, cx);
            return;
        }
        // The file changed on disk: blame is out of date.
        self.blame = None;
        if self.show_blame {
            self.load_blame(cx);
        }
        let path = self.absolute.clone();
        let read = cx.background_spawn(async move {
            let disk = disk_stamp(&path);
            let (text, not_utf8) = read_text(&path)?;
            // Changes kept from a crash or quit come back, still unsaved.
            let kept = crate::unsaved::kept(&path).filter(|kept| *kept != text);
            if kept.is_none() {
                crate::unsaved::forget(&path);
            }
            Ok((text, kept, not_utf8, disk))
        });
        // The newest read wins: an older one still under way is dropped,
        // so two quick writes cannot land out of order.
        self._load = Some(cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            _ = this.update_in(cx, |this, window, cx| {
                match result {
                    // Typed into while it was being read again: the user's
                    // text stays (a save then says the file changed).
                    Ok(_) if this.content == Content::Text && this.dirty => {}
                    Ok((text, kept, not_utf8, disk)) => {
                        this.disk = disk;
                        this.not_utf8 = not_utf8;
                        this.attach_lsp(&text, cx);
                        let restored = kept.is_some();
                        this.saved = Rope::from(text.as_str());
                        let shown = kept.unwrap_or(text);
                        // Read again while it is open (the watcher saw it
                        // written): the user stays where they were. With
                        // the same text (their own save, a touch) nothing
                        // is set at all, since setting the text puts the
                        // cursor and the scroll back at the top.
                        let reread = this.content == Content::Text;
                        let same = reread && this.editor.read(cx).value().as_ref() == shown;
                        if !same {
                            this.editor.update(cx, |editor, cx| {
                                let place = reread
                                    .then(|| (editor.selected_range(), editor.scroll_offset()));
                                let len = shown.len();
                                editor.set_value(shown, window, cx);
                                // Changed underneath (an agent's edit): the
                                // same place in the new text, without
                                // taking the keyboard from where it is.
                                if let Some((selection, scroll)) = place {
                                    let at = |offset: usize| {
                                        let mut offset = offset.min(len);
                                        let text = editor.value();
                                        while !text.is_char_boundary(offset) {
                                            offset -= 1;
                                        }
                                        offset
                                    };
                                    let range = at(selection.start)..at(selection.end);
                                    editor.set_selected_range(range, cx);
                                    editor.set_scroll_offset(scroll, cx);
                                }
                            });
                        }
                        this.content = Content::Text;
                        this.restored = restored;
                        this.text_changed(cx);
                        this.refresh_git_base(cx);
                        if let Some(line) = this.pending_line.take() {
                            this.go_to_line(line, window, cx);
                        }
                        this.update_preview(window, cx);
                    }
                    // A file named like text that is not: its bytes.
                    Err(Content::Binary) => this.show_media(Kind::Text, window, cx),
                    Err(Content::TooLarge(_)) => {
                        let path = this.absolute.clone();
                        let view = cx.new(|cx| LargeFileView::new(path, window, cx));
                        this.content = Content::Large(view);
                    }
                    Err(content) => this.content = content,
                }
                cx.notify();
            });
        }));
    }

    /// Shows the file with its viewer (`Kind::Text`: as bytes).
    fn show_media(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.absolute.clone();
        let view = cx.new(|cx| FilePreview::new(kind, path, window, cx));
        self.content = Content::Media(view);
        cx.notify();
    }

    /// How the file is shown: one of its kind's views.
    pub fn set_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if !self.kind.views().contains(&view) {
            return;
        }
        self.view = view;
        if let Ok(mut views) = LAST_VIEWS.lock() {
            views.insert(self.kind, view);
        }
        self.update_preview(window, cx);
        cx.notify();
    }

    /// Whether the file's text is on screen to type into.
    pub fn takes_keys(&self) -> bool {
        self.content == Content::Text && self.shows_editor()
    }

    /// Whether the code editor is on screen.
    fn shows_editor(&self) -> bool {
        !self.shows_preview() || self.view == View::Split
    }

    /// Whether the rendered side is on screen.
    fn shows_preview(&self) -> bool {
        self.content == Content::Text && self.view != View::Source && !self.kind.views().is_empty()
    }

    /// Hands the preview the editor's text now (made when first needed).
    fn update_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shows_preview() {
            return;
        }
        let preview = match &self.preview {
            Some(preview) => preview.clone(),
            None => {
                let (kind, path) = (self.kind, self.absolute.clone());
                let preview = cx.new(|cx| TextPreview::new(kind, path, window, cx));
                self._preview_events = Some(cx.subscribe_in(
                    &preview,
                    window,
                    |this, _, event: &PreviewEvent, window, cx| this.on_preview(event, window, cx),
                ));
                self.preview = Some(preview.clone());
                preview
            }
        };
        let text: Arc<str> = self.editor.read(cx).value().as_ref().into();
        preview.update(cx, |preview, cx| preview.set_text(text, cx));
    }

    /// Follows typing, once it pauses.
    fn schedule_preview(&mut self, cx: &mut Context<Self>) {
        if !self.shows_preview() {
            return;
        }
        self._preview_sync = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DELAY).await;
            _ = this.update(cx, |this, cx| {
                let (Some(preview), true) = (this.preview.clone(), this.shows_preview()) else {
                    return;
                };
                let text: Arc<str> = this.editor.read(cx).value().as_ref().into();
                preview.update(cx, |preview, cx| preview.set_text(text, cx));
            });
        }));
    }

    fn on_preview(&mut self, event: &PreviewEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            PreviewEvent::OpenPath(path, line) => {
                // After this update: opening reads the open files, this one
                // among them.
                if let Some(open) = self.open_location.clone() {
                    let (path, line) = (path.clone(), line.unwrap_or(0));
                    window.defer(cx, move |window, cx| open(path, line, window, cx));
                }
            }
            PreviewEvent::ReplaceText(text) => self.replace_text(text.clone(), window, cx),
        }
    }

    /// Replaces the whole text as an edit (unsaved until ⌘S), keeping the
    /// cursor's line.
    pub fn replace_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.content != Content::Text || self.not_utf8 {
            return;
        }
        if self.editor.read(cx).value().as_ref() == text.as_str() {
            return;
        }
        let line = self.editor.read(cx).cursor_position().line;
        // Placing the cursor also focuses the editor: only when it is on
        // screen, or the hidden editor would take the keys from the view
        // that made the change.
        let shown = self.shows_editor();
        self.editor.update(cx, |editor, cx| {
            editor.set_value(text, window, cx);
            if shown {
                editor.set_cursor_position(Position { line, character: 0 }, window, cx);
            }
        });
        self.text_changed(cx);
        self.schedule_sync(cx);
        self.update_preview(window, cx);
        // An edit like one typed (a reformat): setting
        // the text tells nobody.
        self.schedule_auto_save(window, cx);
        cx.notify();
    }

    /// Formats (`indent`) or minifies (`None`) a JSON file's text.
    fn reformat_json(
        &mut self,
        indent: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::component::notification::Notification;
        let text = self.editor.read(cx).value().to_string();
        let result = match indent {
            Some(indent) => ph_preview::json::format(&text, indent),
            None => ph_preview::json::minify(&text),
        };
        match result {
            Ok(text) => self.replace_text(text, window, cx),
            Err(err) => window
                .push_notification(Notification::warning(format!("Not valid JSON: {err}")), cx),
        }
    }

    /// Stops a playing video or sound (its tab went to the back).
    pub fn pause_media(&mut self, cx: &mut Context<Self>) {
        if let Content::Media(view) = &self.content {
            view.update(cx, |view, cx| view.pause(cx));
        }
    }

    /// Keeps the unsaved text on disk a second after the last change, so a
    /// crash or quit loses at most that second.
    fn schedule_keep(&mut self, cx: &mut Context<Self>) {
        self._keep = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(1))
                .await;
            let Ok((path, text)) = this.update(cx, |this, cx| {
                (
                    this.absolute.clone(),
                    this.editor.read(cx).value().to_string(),
                )
            }) else {
                return;
            };
            let keep = cx
                .background_spawn(async move { crate::unsaved::keep(&path, &text) })
                .await;
            if let Err(err) = keep {
                tracing::warn!("keeping unsaved changes failed: {err}");
            }
        }));
    }

    /// Throws away changes restored after a crash: the file as it is on disk.
    fn discard_restored(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::unsaved::forget(&self.absolute);
        self.restored = false;
        self._keep = None;
        // No longer the user's text: a read keeps what is unsaved, and
        // would leave the restored text standing.
        self.dirty = false;
        self.load(window, cx);
    }

    fn save(&mut self, _: &SaveFile, window: &mut Window, cx: &mut Context<Self>) {
        self.save_file(window, cx).detach();
    }

    fn auto_save(&self, cx: &gpui_kit::App) -> ph_theme::AutoSave {
        ph_theme::preferences::preferences(cx).editor.auto_save
    }

    /// Auto save "after a pause": writes the file once typing has stopped
    /// for [`AUTO_SAVE_PAUSE`] (each keystroke starts the wait again).
    fn schedule_auto_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.auto_save(cx) != ph_theme::AutoSave::AfterPause {
            self._auto_save = None;
            return;
        }
        self._auto_save = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(AUTO_SAVE_PAUSE).await;
            _ = this.update_in(cx, |this, window, cx| this.save_by_itself(window, cx));
        }));
    }

    /// Saves without being asked, when there is something to save. Never
    /// what only the user may decide (⌘S): not after a save that failed
    /// (the file changed on disk, or could not be written), not text
    /// brought back after a crash (the file may be newer; the footer offers
    /// to discard it), and not while another save is under way (its outcome
    /// decides; this one runs after it).
    fn save_by_itself(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saves_under_way > 0 {
            self.auto_save_due = true;
            return;
        }
        if self.saves_by_itself(cx) {
            self.write(false, window, cx).detach();
        }
    }

    /// What auto save would do now, for a tab being closed: resolves to
    /// whether the file was written. Like every save by itself it refuses
    /// what only the user may decide (the footer then says why).
    pub fn save_unasked(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        self.write(false, window, cx)
    }

    /// Whether auto save is on and would write this file now. Closing such
    /// a file needs no question: it is written (see `FilesPanel`).
    pub fn saves_by_itself(&self, cx: &gpui_kit::App) -> bool {
        self.auto_save(cx) != ph_theme::AutoSave::Off
            && self.dirty
            && !self.restored
            && self.save_error.is_none()
    }

    /// Writes the text to the file. Resolves to whether it was saved (a
    /// failure shows in the footer).
    pub fn save_file(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        self.write(true, window, cx)
    }

    /// Writes the text to the file, `asked` by the user or by itself (auto
    /// save, which does not bring back a file that is gone).
    fn write(&mut self, asked: bool, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        if self.content != Content::Text || self.not_utf8 {
            return Task::ready(false);
        }
        // The text being written; typing on meanwhile stays unsaved.
        let text = self.editor.read(cx).text().clone();
        let path = self.absolute.clone();
        let written = text.clone();
        // One write at a time, each starting where the last left the file:
        // two at once share the temporary file's name (a file cut short on
        // a slow drive), and the second would find the file "changed on
        // disk" by the first.
        let (done, is_done) = smol::channel::bounded::<()>(1);
        let before = self.last_save.replace(is_done);
        self.saves_under_way += 1;
        cx.spawn_in(window, async move |this, cx| {
            if let Some(before) = before {
                _ = before.recv().await;
            }
            let expected = this.read_with(cx, |this, _| this.disk).ok().flatten();
            let result = cx
                .background_spawn(async move {
                    // Changed on disk since it was read here: not written
                    // over unasked (the next save does write it).
                    match (expected, disk_stamp(&path)) {
                        (Some(expected), Some(now)) if expected != now => {
                            return Err(SaveError::Changed(now));
                        }
                        (Some(_), None) if !asked => return Err(SaveError::Gone),
                        _ => {}
                    }
                    write_rope(&path, &written).map_err(SaveError::Io)?;
                    Ok(disk_stamp(&path))
                })
                .await;
            drop(done);
            this.update_in(cx, |this, window, cx| {
                this.saves_under_way = this.saves_under_way.saturating_sub(1);
                let saved = result.is_ok();
                match result {
                    Ok(disk) => {
                        this.disk = disk;
                        this.saved = text;
                        this.restored = false;
                        this.save_error = None;
                        this.text_changed(cx);
                        if let Some(lsp) = this.lsp.clone() {
                            lsp.update(cx, |lsp, _| lsp.saved(&this.absolute));
                        }
                        this.blame = None;
                        if this.show_blame {
                            this.load_blame(cx);
                        }
                    }
                    Err(SaveError::Changed(now)) => {
                        this.disk = Some(now);
                        this.save_error = Some(
                            "The file changed on disk since it was opened. Save again to write over it, or close without saving to keep the change."
                                .into(),
                        );
                    }
                    Err(SaveError::Gone) => {
                        this.save_error = Some(
                            "The file is no longer on disk. Save to write it again, or close without saving."
                                .into(),
                        );
                    }
                    Err(SaveError::Io(err)) => {
                        this.save_error = Some(format!("Could not save: {err}").into())
                    }
                }
                if this.saves_under_way == 0 && std::mem::take(&mut this.auto_save_due) {
                    this.save_by_itself(window, cx);
                }
                cx.notify();
                saved
            })
            .unwrap_or(false)
        })
    }

    /// Reads the file as Git has it staged again (it was staged, or the
    /// file was opened), then marks the changed lines.
    pub fn refresh_git_base(&mut self, cx: &mut Context<Self>) {
        let (root, relative) = (self.root.clone(), self.relative.to_string());
        let read = cx.background_spawn(async move {
            ph_git::files::staged_text(&root, &relative).map(std::sync::Arc::<str>::from)
        });
        self._git_base = Some(cx.spawn(async move |this, cx| {
            let base = read.await;
            _ = this.update(cx, |this, cx| {
                this.git_base = base;
                this.schedule_line_marks(cx);
            });
        }));
    }

    /// Works out the changed lines a moment after typing stops, off the UI
    /// thread.
    fn schedule_line_marks(&mut self, cx: &mut Context<Self>) {
        let Some(base) = self.git_base.clone() else {
            if !self.line_marks.is_empty() {
                self.line_marks = Rc::default();
                cx.notify();
            }
            return;
        };
        let text = self.editor.read(cx).text().clone();
        // Too big to diff on every pause: no marks.
        if text.len() > MAX_MARKED_BYTES {
            return;
        }
        self._marks = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LINE_MARKS_DELAY).await;
            let marks = cx
                .background_spawn(async move { line_changes(&base, &text.to_string()) })
                .await;
            _ = this.update(cx, |this, cx| {
                if *this.line_marks != marks {
                    this.line_marks = Rc::new(marks);
                    cx.notify();
                }
            });
        }));
    }

    /// Whether the text can be changed (not shown read-only).
    fn editable(&self) -> bool {
        self.content == Content::Text && !self.not_utf8
    }

    /// Applies a line command to the text and the main selection; one undo
    /// step.
    fn edit_lines(
        &mut self,
        command: impl FnOnce(&str, std::ops::Range<usize>) -> Option<editing::Edit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editable() {
            return;
        }
        let edit = {
            let editor = self.editor.read(cx);
            command(&editor.text().to_string(), editor.selected_range())
        };
        if let Some(edit) = edit {
            self.apply_edit(edit, window, cx);
        }
    }

    fn apply_edit(&mut self, edit: editing::Edit, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(edit.range, cx);
            editor.replace(edit.insert, window, cx);
            editor.set_selected_range(edit.select, cx);
        });
    }

    fn toggle_comment(
        &mut self,
        _: &crate::ToggleComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(comment) = editing::comment_for(&self.relative) else {
            return;
        };
        self.edit_lines(
            |text, selection| Some(editing::toggle_comment(text, selection, comment)),
            window,
            cx,
        );
    }

    /// The lines around the cursor (the one before to the one after) and
    /// where they start: enough for word deletion, without copying a long
    /// file on each key.
    fn lines_around(&self, cx: &gpui_kit::App) -> (String, usize, usize) {
        let editor = self.editor.read(cx);
        let (text, cursor) = (editor.text(), editor.cursor());
        let row = text.offset_to_point(cursor).row;
        let last = text.lines_len().saturating_sub(1);
        let start = text.line_start_offset(row.saturating_sub(1));
        let end = text.line_end_offset((row + 1).min(last));
        (text.slice(start..end).to_string(), start, cursor - start)
    }

    fn delete_word_left(
        &mut self,
        _: &crate::DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_word(true, window, cx);
    }

    fn delete_word_right(
        &mut self,
        _: &crate::DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_word(false, window, cx);
    }

    /// Deletes a word, as VS Code does: only up to the line's start or end
    /// (there, only the line break); the editor's own word deletion does
    /// the rest, at every cursor.
    fn delete_word(&mut self, left: bool, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::input as edit;
        if !self.editable() {
            return;
        }
        let focus = self.editor.read(cx).focus_handle(cx);
        if self.editor.read(cx).selected_range().is_empty() {
            let (text, base, cursor) = self.lines_around(cx);
            let range = if left {
                editing::delete_word_left(&text, cursor)
            } else {
                editing::delete_word_right(&text, cursor)
            };
            if let Some(range) = range {
                let range = base + range.start..base + range.end;
                let at = range.start;
                self.apply_edit(
                    editing::Edit {
                        range,
                        insert: String::new(),
                        select: at..at,
                    },
                    window,
                    cx,
                );
                return;
            }
        }
        if left {
            focus.dispatch_action(&edit::DeleteToPreviousWordStart, window, cx);
        } else {
            focus.dispatch_action(&edit::DeleteToNextWordEnd, window, cx);
        }
    }

    /// ⌘D: the word at the cursor first, then each next place the selected
    /// text appears gets a cursor of its own.
    fn select_next_occurrence(
        &mut self,
        _: &crate::SelectNextOccurrence,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.content != Content::Text {
            return;
        }
        let (selection, text) = {
            let editor = self.editor.read(cx);
            (editor.selected_range(), editor.text().clone())
        };
        if selection.is_empty() {
            if let Some((_, range)) = code_intel::word_in_rope(&text, selection.start) {
                self.occurrences = None;
                self.editor
                    .update(cx, |editor, cx| editor.set_selected_range(range, cx));
            }
            return;
        }
        let needle = text.slice(selection.clone()).to_string();
        // Go on from the last one added while they are of the same text.
        let from = match &self.occurrences {
            Some((first, last)) if *first == selection => last.end,
            _ => selection.end,
        };
        let haystack = text.to_string();
        let Some(next) = editing::next_occurrence(&haystack, &needle, from, &selection) else {
            return;
        };
        self.occurrences = Some((selection, next.clone()));
        self.editor
            .update(cx, |editor, cx| editor.add_selection(next, cx));
    }

    /// Ctrl+G: asks for a line (or `line:column`) and goes there.
    fn ask_go_to_line(&mut self, _: &crate::GoToLine, window: &mut Window, cx: &mut Context<Self>) {
        if self.content != Content::Text {
            return;
        }
        let (current, total) = {
            let editor = self.editor.read(cx);
            (editor.cursor_position().line + 1, editor.text().lines_len())
        };
        let view = cx.weak_entity();
        crate::name_dialog::ask_name(
            format!("Go to line (1–{total}, now {current})"),
            "Go",
            String::new(),
            false,
            window,
            cx,
            Rc::new(move |typed, window, cx| {
                let (line, column) = editing::parse_line_column(&typed)
                    .ok_or_else(|| "Type a line number, or line:column.".to_string())?;
                _ = view.update(cx, |view, cx| {
                    view.editor.update(cx, |editor, cx| {
                        let line = line.min(total.saturating_sub(1) as u32);
                        editor.set_cursor_position(
                            Position {
                                line,
                                character: column,
                            },
                            window,
                            cx,
                        );
                        center_line(editor, line, cx);
                        editor.focus(window, cx);
                    });
                });
                Ok(())
            }),
        );
    }

    /// Drops the unsaved changes (the tab is closing without saving): they
    /// are not kept for next time either.
    pub fn discard_changes(&mut self, cx: &mut Context<Self>) {
        self.dirty = false;
        self.restored = false;
        self._keep = None;
        crate::unsaved::forget(&self.absolute);
        cx.notify();
    }
}

/// Scrolls `line` (0-based) to the middle of the editor when it is out of
/// sight, as VS Code does after a jump; a line on screen stays where it is.
fn center_line(editor: &mut EditorState, line: u32, cx: &mut Context<EditorState>) {
    let (Some(height), Some(rows)) = (editor.line_height(), editor.visible_row_range()) else {
        return;
    };
    if rows.contains(&(line as usize)) {
        return;
    }
    let viewport = editor.input_bounds().size.height;
    if viewport <= gpui_kit::px(0.) {
        return;
    }
    let top = (height * line as f32 - viewport / 2.).max(gpui_kit::px(0.));
    let offset = editor.scroll_offset();
    editor.set_scroll_offset(gpui_kit::point(offset.x, -top), cx);
}

/// Files bigger than this get no changed-line marks.
const MAX_MARKED_BYTES: usize = 4 * 1024 * 1024;
/// The marks follow typing this long after it stops.
const LINE_MARKS_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

#[derive(Clone, Copy)]
struct LineMarkColors {
    added: gpui_kit::Hsla,
    modified: gpui_kit::Hsla,
    deleted: gpui_kit::Hsla,
}

/// The marks (sorted by line) on the laid-out `rows` of a text of `lines`
/// lines. The editor places a line above the ones it laid out on the first
/// of them, so a mark outside must never be asked for; and a file changed
/// throughout has far more marks than rows. A mark past the last line (lines
/// deleted at the end) is drawn under the last one.
fn marks_on_rows<'a>(
    marks: &'a [(usize, LineChange)],
    rows: &std::ops::Range<usize>,
    lines: usize,
) -> &'a [(usize, LineChange)] {
    let row = |line: usize| line.min(lines.saturating_sub(1));
    let first = marks.partition_point(|(line, _)| row(*line) < rows.start);
    let end = marks.partition_point(|(line, _)| row(*line) < rows.end);
    &marks[first..end.max(first)]
}

/// Paints the changed-line bars just left of the text, on the lines the
/// editor laid out this frame (it paints first).
fn paint_line_marks(
    editor: &Entity<EditorState>,
    marks: &[(usize, LineChange)],
    colors: LineMarkColors,
    bounds: gpui_kit::Bounds<gpui_kit::Pixels>,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::{Bounds, ContentMask, fill, point, px, size};
    let state = editor.read(cx);
    let text = state.text();
    let lines = text.lines_len();
    let scroll_x = state.scroll_offset().x;
    let Some(rows) = state.visible_row_range() else {
        return;
    };
    let mut quads = Vec::new();
    for &(line, change) in marks_on_rows(marks, &rows, lines) {
        let offset = if line < lines {
            text.line_start_offset(line)
        } else {
            text.line_start_offset(lines.saturating_sub(1))
        };
        let Some(at) = state.range_to_bounds(&(offset..offset)) else {
            continue;
        };
        // Where the text starts, however far it is scrolled sideways.
        let x = at.left() - scroll_x - px(7.);
        let quad = match change {
            LineChange::Added | LineChange::Modified => fill(
                Bounds::new(point(x, at.top()), size(px(3.), at.size.height)),
                if change == LineChange::Added {
                    colors.added
                } else {
                    colors.modified
                },
            ),
            LineChange::Deleted => {
                let y = if line < lines { at.top() } else { at.bottom() };
                fill(
                    Bounds::new(point(x - px(1.), y - px(3.)), size(px(6.), px(6.))),
                    colors.deleted,
                )
            }
        };
        quads.push(quad);
    }
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for quad in quads {
            window.paint_quad(quad);
        }
    });
}

/// Writes `text` to `path` chunk by chunk, without first copying it into one
/// string.
/// Why a save did not write.
enum SaveError {
    /// The file changed on disk since it was read (its stamp now).
    Changed((std::time::SystemTime, u64)),
    /// The file was removed or renamed, and nobody asked for it back.
    Gone,
    Io(std::io::Error),
}

/// A file's change time and length, to notice it changed.
fn disk_stamp(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Writes `text` to `path` whole or not at all: beside it first, then moved
/// over it (a full disk or a dropped network drive never leaves it cut
/// short), keeping its permissions; a link is followed, so the file it
/// points at is the one written. Where nothing can be written beside it,
/// the file is written in place.
fn write_rope(path: &std::path::Path, text: &Rope) -> std::io::Result<()> {
    use std::io::Write as _;
    let write = |file: std::fs::File| -> std::io::Result<std::fs::File> {
        let mut out = std::io::BufWriter::new(file);
        for chunk in text.chunks() {
            out.write_all(chunk.as_bytes())?;
        }
        out.into_inner().map_err(|err| err.into_error())
    };
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = target.with_file_name(format!(".{name}.{}.pilothouse", std::process::id()));
    let Ok(file) = std::fs::File::create(&temporary) else {
        return write(std::fs::File::create(path)?).map(drop);
    };
    let written = write(file).and_then(|file| file.sync_all());
    let result = written.and_then(|()| {
        if let Ok(meta) = std::fs::metadata(&target) {
            let _ = std::fs::set_permissions(&temporary, meta.permissions());
        }
        std::fs::rename(&temporary, &target)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Reads a file as text (and whether it was not UTF-8, so shown with
/// replacement characters), or explains why it cannot be shown as text.
fn read_text(path: &std::path::Path) -> Result<(String, bool), Content> {
    use std::io::Read as _;
    // The file a link points at. A device, a pipe or a socket says it is
    // empty and then never ends (or never answers): none is opened.
    let meta = std::fs::metadata(path).map_err(|err| Content::Failed(err.to_string().into()))?;
    if !meta.is_file() {
        return Err(Content::Failed("Not a regular file".into()));
    }
    let size = meta.len();
    if size > MAX_EDITABLE_BYTES {
        // Only text goes to the large-file viewer.
        let mut head = vec![0u8; BINARY_SNIFF_BYTES];
        let file =
            std::fs::File::open(path).map_err(|err| Content::Failed(err.to_string().into()))?;
        let read = crate::large::index::read_at(&file, &mut head, 0)
            .map_err(|err| Content::Failed(err.to_string().into()))?;
        if head[..read].contains(&0) {
            return Err(Content::Binary);
        }
        return Err(Content::TooLarge(size));
    }
    // Never more than the limit, whatever the length said: the file may
    // have grown since it was asked.
    let mut bytes = Vec::with_capacity(size as usize);
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_EDITABLE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|err| Content::Failed(err.to_string().into()))?;
    if bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
        return Err(Content::Binary);
    }
    if bytes.len() as u64 > MAX_EDITABLE_BYTES {
        return Err(Content::TooLarge(bytes.len() as u64));
    }
    match String::from_utf8(bytes) {
        Ok(text) => Ok((text, false)),
        Err(err) => Ok((String::from_utf8_lossy(err.as_bytes()).into_owned(), true)),
    }
}

/// The highlighter accepts a file extension or a well-known file name.
fn language_for(relative: &str) -> String {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    match name.rsplit_once('.') {
        Some((_, extension)) if !extension.is_empty() => extension.to_lowercase(),
        _ => name.to_string(),
    }
}

impl Focusable for FileView {
    fn focus_handle(&self, cx: &gpui_kit::App) -> FocusHandle {
        self.editor.read(cx).focus_handle(cx)
    }
}

/// The editor's right-click menu: asking the agent first (when there is a
/// chat), then code navigation (with a language server), then the usual
/// editing items.
/// A link to lines `start`–`end` of `path` at `commit` on the host.
fn line_link(
    repo: &ph_git::remote::HostedRepo,
    commit: &str,
    path: &str,
    start: u32,
    end: u32,
) -> String {
    let lines = if start == end {
        format!("L{start}")
    } else if repo.host.contains("gitlab") {
        format!("L{start}-{end}")
    } else {
        format!("L{start}-L{end}")
    };
    let blob = if repo.host.contains("gitlab") {
        "-/blob"
    } else {
        "blob"
    };
    format!(
        "https://{}/{}/{}/{blob}/{commit}/{}#{lines}",
        repo.host,
        repo.owner,
        repo.name,
        ph_ui::platform::url_path(path)
    )
}

/// One line of the editor's menu: a label, whether it can be chosen, and
/// its action; `None` is a separator.
type MenuLine = Option<(SharedString, bool, Box<dyn gpui_kit::Action>)>;

/// The editor's right-click menu, as lines (see [`editor_menu`]).
fn editor_menu_lines(asks: bool, navigates: bool) -> Vec<MenuLine> {
    use gpui_kit::component::input as edit;
    let item = |label: &str, action: Box<dyn gpui_kit::Action>| {
        Some((SharedString::from(label.to_string()), true, action))
    };
    let navigation = |label: &str, action: Box<dyn gpui_kit::Action>| {
        Some((SharedString::from(label.to_string()), navigates, action))
    };
    let mut lines = Vec::new();
    if asks {
        lines.extend([
            item("Add to Chat", Box::new(AskAboutSelection)),
            item("Explain", Box::new(ExplainSelection)),
            item("Find Bugs", Box::new(FindBugsInSelection)),
            item("Write Tests", Box::new(WriteTestsForSelection)),
        ]);
        // What an agent says the code does is asked above; who asked for
        // this line and why is looked up, with no agent run.
        if EXPLAINS.load(std::sync::atomic::Ordering::Relaxed) {
            lines.push(item("Why Is This Here?", Box::new(WhyIsThisHere)));
        }
        lines.push(None);
    }
    lines.extend([
        // Without a language server they still find declarations and
        // uses by name.
        item("Go to Definition", Box::new(edit::GoToDefinition)),
        item("Find References", Box::new(FindReferences)),
        navigation("Rename Symbol", Box::new(RenameSymbol)),
        navigation("Code Actions", Box::new(edit::ToggleCodeActions)),
        None,
        item("Undo", Box::new(edit::Undo)),
        item("Redo", Box::new(edit::Redo)),
        None,
        item("Cut", Box::new(edit::Cut)),
        item("Copy", Box::new(edit::Copy)),
        item("Paste", Box::new(edit::Paste)),
        item("Copy as Markdown", Box::new(CopyAsMarkdown)),
        item("Copy Reference (path:lines)", Box::new(CopyReference)),
    ]);
    if asks {
        lines.push(item("Copy Link to Lines", Box::new(CopyLinkToLines)));
    }
    lines.extend([
        None,
        item("Find", Box::new(edit::Search)),
        item("Replace", Box::new(edit::Replace)),
        item("Select All", Box::new(edit::SelectAll)),
    ]);
    if asks {
        lines.extend([
            None,
            item("Copy Path", Box::new(CopyFilePath)),
            item("Copy Relative Path", Box::new(CopyFileRelativePath)),
            item(ph_ui::platform::reveal_label(), Box::new(RevealFile)),
            item("Reveal in Files", Box::new(RevealInFiles)),
        ]);
    }
    lines
}

/// The editor's right-click menu, as the system draws it.
fn editor_menu(
    mut menu: gpui_kit::component::native_menu::NativeMenu,
    asks: bool,
    navigates: bool,
) -> gpui_kit::component::native_menu::NativeMenu {
    for line in editor_menu_lines(asks, navigates) {
        menu = match line {
            Some((label, enabled, action)) => menu.menu_with_disabled(label, !enabled, action),
            None => menu.separator(),
        };
    }
    menu
}

impl Render for FileView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.content {
            Content::Text if self.shows_preview() && self.preview.is_some() => {
                let preview = self.preview.clone().map(|p| p.into_any_element());
                let editor = self.render_editor(cx);
                match self.view {
                    View::Split => h_flex()
                        .size_full()
                        .child(div().flex_1().min_w_0().h_full().child(editor))
                        .child(div().w_px().h_full().bg(cx.theme().border))
                        .child(div().flex_1().min_w_0().h_full().children(preview))
                        .into_any_element(),
                    _ => div().size_full().children(preview).into_any_element(),
                }
            }
            Content::Text => self.render_editor(cx),
            Content::Media(view) => view.clone().into_any_element(),
            Content::Binary => EmptyState::new("Binary file")
                .icon(Icons::File)
                .description("This file is not text, so it is not shown here.")
                .into_any_element(),
            Content::Loading => div().size_full().into_any_element(),
            Content::Large(view) => view.clone().into_any_element(),
            // Briefly, until the viewer is made.
            Content::TooLarge(_) => div().size_full().into_any_element(),
            Content::Failed(reason) => EmptyState::new("Could not open file")
                .icon(Icons::CircleAlert)
                .description(reason.clone())
                .into_any_element(),
        };
        let body = match (&self.blame, self.show_blame, &self.content) {
            (Some(blamed), true, Content::Text) if !self.shows_preview() => {
                blame_view::render(blamed.clone(), cx)
            }
            _ => body,
        };
        // The cursor's line and blame belong to the editor.
        let is_text = self.content == Content::Text && self.shows_editor();
        v_flex()
            .key_context(FILE_VIEW_CONTEXT)
            .on_action(cx.listener(Self::save))
            .on_action(
                cx.listener(|this, _: &gpui_kit::component::input::Search, window, cx| {
                    this.show_find(false, window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &gpui_kit::component::input::Replace, window, cx| {
                    this.show_find(true, window, cx)
                },
            ))
            .on_action(cx.listener(Self::find_references))
            .on_action(cx.listener(Self::rename_symbol))
            .on_action(cx.listener(Self::show_outline))
            .on_action(cx.listener(Self::ask_about_selection))
            .on_action(cx.listener(Self::explain_selection))
            .on_action(cx.listener(Self::find_bugs_in_selection))
            .on_action(cx.listener(Self::write_tests_for_selection))
            .on_action(cx.listener(Self::why_is_this_here))
            .on_action(cx.listener(Self::copy_as_markdown))
            .on_action(cx.listener(Self::copy_reference))
            .on_action(cx.listener(Self::copy_link_to_lines))
            .on_action(cx.listener(Self::toggle_comment))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(|this, _: &crate::MoveLineUp, window, cx| {
                this.edit_lines(
                    |text, selection| editing::move_lines(text, selection, true),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &crate::MoveLineDown, window, cx| {
                this.edit_lines(
                    |text, selection| editing::move_lines(text, selection, false),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &crate::CopyLineUp, window, cx| {
                this.edit_lines(
                    |text, selection| Some(editing::copy_lines(text, selection, false)),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &crate::CopyLineDown, window, cx| {
                this.edit_lines(
                    |text, selection| Some(editing::copy_lines(text, selection, true)),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &crate::DeleteLine, window, cx| {
                this.edit_lines(
                    |text, selection| Some(editing::delete_lines(text, selection)),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &crate::InsertLineBelow, window, cx| {
                this.edit_lines(
                    |text, selection| Some(editing::open_line(text, selection.end, true)),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &crate::InsertLineAbove, window, cx| {
                this.edit_lines(
                    |text, selection| Some(editing::open_line(text, selection.start, false)),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(Self::select_next_occurrence))
            .on_action(cx.listener(Self::ask_go_to_line))
            .on_action(cx.listener(|this, _: &CopyFilePath, _, cx| {
                let path = this.absolute.to_string_lossy().into_owned();
                ph_ui::copy_with_toast(path, "the path", cx);
            }))
            .on_action(cx.listener(|this, _: &CopyFileRelativePath, _, cx| {
                ph_ui::copy_with_toast(this.relative.to_string(), "the relative path", cx);
            }))
            .on_action(cx.listener(|this, _: &RevealFile, _, cx| {
                ph_ui::platform::reveal(&this.absolute, cx)
            }))
            .on_action(
                cx.listener(|_, _: &RevealInFiles, _, cx| cx.emit(FileViewEvent::RevealInTree)),
            )
            .size_full()
            .when(self.asks, |this| this.child(self.render_toolbar(cx)))
            .when(!self.asks, |this| {
                this.children(self.render_lone_toolbar(cx))
            })
            .child(div().flex_1().min_h_0().child(body))
            // The offer to install the language's server: a line of its
            // own over the footer, so it is read whole in a narrow pane.
            .when(is_text, |this| {
                this.children(self.render_server_offer(cx))
                    .child(self.render_footer(cx))
            })
    }
}

impl FileView {
    /// The code editor.
    /// Opens find (and replace) over the editor. A file shown rendered
    /// alone goes to its text first: that is what is searched.
    fn show_find(&mut self, replacing: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.content != Content::Text {
            return;
        }
        if !self.shows_editor() {
            self.set_view(View::Source, window, cx);
        }
        self.find
            .update(cx, |find, cx| find.show(replacing, window, cx));
    }

    /// The editor, with the find bar over it while that is open.
    fn render_editor(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let editor = self.render_editor_alone(cx);
        if self.content != Content::Text || !self.find.read(cx).is_open() {
            return editor;
        }
        v_flex()
            .size_full()
            .child(self.find.clone())
            .child(div().flex_1().min_h_0().child(editor))
            .into_any_element()
    }

    fn render_editor_alone(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let markdown = self.kind == Kind::Markdown;
        match &self.content {
            Content::Text => div()
                .size_full()
                .when(markdown, |this| {
                    this.capture_key_down(cx.listener(Self::continue_markdown_list))
                })
                // Ctrl+click (⌘ on a Mac) goes to the definition, whether or
                // not the pointer rested on the name first: the editor jumps
                // only once a lookup made while hovering came back.
                .on_mouse_up(
                    gpui_kit::MouseButton::Left,
                    cx.listener(|this, event: &gpui_kit::MouseUpEvent, window, cx| {
                        let modifiers = event.modifiers;
                        if !modifiers.secondary(cx)
                            || modifiers.alt
                            || modifiers.shift
                            || event.click_count != 1
                            || !this.editor.read(cx).selected_range().is_empty()
                        {
                            return;
                        }
                        let focus = this.editor.read(cx).focus_handle(cx);
                        window.defer(cx, move |window, cx| {
                            if focus.is_focused(window) {
                                focus.dispatch_action(
                                    &gpui_kit::component::input::GoToDefinition,
                                    window,
                                    cx,
                                );
                            }
                        });
                    }),
                )
                .child({
                    let asks = self.asks;
                    let navigates = self
                        .lsp
                        .as_ref()
                        .is_some_and(|lsp| lsp.read(cx).is_open(&self.absolute));
                    // No fill of its own: the code sits on the pane's
                    // colour, the same the theme gives the line-number
                    // gutter (opaque, so scrolled code never shows under it).
                    let editor = Editor::new(&self.editor)
                        .readonly(self.not_utf8)
                        .appearance(false)
                        .size_full();
                    editor
                        .context_menu(move |menu, _, _| editor_menu(menu, asks, navigates))
                        .into_any_element()
                })
                .when(!self.line_marks.is_empty(), |this| {
                    let (editor, marks) = (self.editor.clone(), self.line_marks.clone());
                    let colors = LineMarkColors {
                        added: cx.theme().success,
                        modified: cx.theme().info,
                        deleted: cx.theme().danger,
                    };
                    this.relative().child(
                        gpui_kit::canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                paint_line_marks(&editor, &marks, colors, bounds, window, cx)
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                })
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }

    /// Enter in a Markdown list item starts the next item; in an empty one,
    /// ends the list.
    fn continue_markdown_list(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        if keystroke.key != "enter" || keystroke.modifiers.modified() || self.not_utf8 {
            return;
        }
        // Not the find bar's Enter, only the text's.
        if !self.editor.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        let editor = self.editor.read(cx);
        let range = editor.selected_range();
        if !range.is_empty() {
            return;
        }
        let text = editor.value();
        let cursor = range.start.min(text.len());
        let line_start = text[..cursor].rfind('\n').map_or(0, |at| at + 1);
        // Only at the end of the line.
        if !text[cursor..].starts_with('\n') && cursor != text.len() {
            return;
        }
        let Some(next) = ph_preview::blocks::continue_list(&text[line_start..cursor]) else {
            return;
        };
        self.editor.update(cx, |editor, cx| match next {
            ph_preview::blocks::Continue::Item(prefix) => {
                editor.insert(format!("\n{prefix}"), window, cx);
            }
            ph_preview::blocks::Continue::End => {
                editor.set_selected_range(line_start..cursor, cx);
                editor.insert("", window, cx);
            }
        });
        cx.stop_propagation();
    }
}

impl FileView {
    /// The path as breadcrumbs, and the blame toggle.
    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let parts: Vec<String> = self.relative.split('/').map(str::to_string).collect();
        let last = parts.len().saturating_sub(1);
        let (icon, tint) = ph_ui::file_icon(&self.relative);
        h_flex()
            .flex_none()
            .h_8()
            .px_3()
            .gap_1()
            .overflow_hidden()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            // The path gives way first when the pane is narrow, so the
            // buttons stay reachable.
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_hidden()
                    .children(parts.into_iter().enumerate().map(|(ix, part)| {
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .when(ix == last, |this| {
                                this.child(Icon::new(icon).xsmall().text_color(tint))
                                    .text_color(cx.theme().foreground)
                            })
                            .child(part)
                            .when(ix < last, |this| this.child(div().opacity(0.5).child("›")))
                    })),
            )
            .when_some(self.blame_error.clone(), |this, error| {
                this.child(div().min_w_0().truncate().child(error))
            })
            .children(self.render_kind_actions(cx))
            .children(self.render_view_switch(cx))
            // Blame, while it shows, says so and turns off here.
            .when(self.show_blame, |this| {
                this.child(
                    Button::new("hide-blame")
                        .ghost()
                        .xsmall()
                        .icon(Icons::GitBranch)
                        .label("Blame")
                        .selected(true)
                        .tooltip("Hide blame")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_blame(cx))),
                )
            })
            .children(self.render_more_menu(cx))
    }

    /// Everything else the file offers, behind one button: finding,
    /// symbols, asking the agent, blame. They were buttons of their own,
    /// always in view though most are used now and then; the keyboard and
    /// the right-click menu reach them too.
    fn render_more_menu(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        if self.content != Content::Text || !self.shows_editor() {
            return None;
        }
        let view = cx.weak_entity();
        let (asks, blame) = (self.asks, self.show_blame);
        let navigates = self
            .lsp
            .as_ref()
            .is_some_and(|lsp| lsp.read(cx).is_open(&self.absolute));
        Some(
            Button::new("file-more")
                .ghost()
                .xsmall()
                .icon(IconName::Ellipsis)
                .accessibility_label("More for this file")
                .tooltip("Find, symbols, ask the agent, blame")
                .menu(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                    use gpui_kit::component::menu::PopupMenuItem;
                    let item =
                        |label: &'static str, icon: Icon| PopupMenuItem::new(label).icon(icon);
                    let mut menu = menu.item({
                        let view = view.clone();
                        item("Find in this file", Icon::new(IconName::Search)).on_click(
                            move |_, window, cx| {
                                _ = view.update(cx, |view, cx| view.show_find(false, window, cx));
                            },
                        )
                    });
                    if navigates {
                        menu = menu
                            .item(
                                item("Symbols in this file", Icon::new(IconName::Menu)).on_click(
                                    |_, window, cx| {
                                        window.dispatch_action(Box::new(ShowOutline), cx)
                                    },
                                ),
                            )
                            .item(
                                item(
                                    "Uses of the symbol at the cursor",
                                    Icon::new(ph_ui::Icons::Crosshair),
                                )
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(FindReferences), cx)
                                }),
                            );
                    }
                    if asks {
                        menu = AskIntent::ALL.iter().fold(
                            menu.separator().label("Ask the agent about the selection"),
                            |menu, intent| {
                                let (view, intent) = (view.clone(), *intent);
                                menu.item(
                                    item(intent.menu_label(), Icon::new(ph_ui::Icons::Sparkles))
                                        .on_click(move |_, _, cx| {
                                            _ = view.update(cx, |view, cx| view.ask(intent, cx));
                                        }),
                                )
                            },
                        );
                    }
                    let view = view.clone();
                    menu.separator().item(
                        item(
                            if blame {
                                "Hide blame"
                            } else {
                                "Show blame (who changed each line)"
                            },
                            Icon::new(Icons::GitBranch),
                        )
                        .on_click(move |_, _, cx| {
                            _ = view.update(cx, |view, cx| view.toggle_blame(cx));
                        }),
                    )
                })
                .into_any_element(),
        )
    }

    /// The bar of a file shown alone in a window: what its kind offers
    /// (edit a picture or a video in Studio, the Markdown views, format
    /// JSON), without the path, asking and blame, which need a workspace.
    /// No bar when the kind offers nothing.
    fn render_lone_toolbar(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let mut items = self.render_kind_actions(cx);
        items.extend(self.render_view_switch(cx));
        if items.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .flex_none()
                .h_8()
                .px_3()
                .gap_1()
                .justify_end()
                .overflow_hidden()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .children(items)
                .into_any_element(),
        )
    }

    /// Source, preview or both: a segmented switch.
    fn render_view_switch(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let views = self.kind.views();
        if self.content != Content::Text || views.len() < 2 {
            return None;
        }
        let theme = cx.theme();
        Some(
            h_flex()
                .flex_none()
                .p_0p5()
                .gap_0p5()
                .rounded(theme.radius)
                .bg(theme.secondary)
                .children(views.iter().map(|view| {
                    let (view, current) = (*view, *view == self.view);
                    Button::new(SharedString::from(format!("view-{}", view.key())))
                        .ghost()
                        .xsmall()
                        .label(view.label())
                        .selected(current)
                        .tooltip(ph_ui::tip(match view {
                            View::Source => "The file's text",
                            View::Preview => "The file rendered",
                            View::Split => "The text and the rendering side by side",
                        }))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.set_view(view, window, cx)),
                        )
                }))
                .into_any_element(),
        )
    }

    /// What the kind of file offers: formatting JSON, opening HTML in the
    /// browser, a media file in its own app.
    fn render_kind_actions(&self, cx: &mut Context<Self>) -> Vec<gpui_kit::AnyElement> {
        let mut actions = Vec::new();
        let text = self.content == Content::Text;
        if text && self.kind == Kind::Json && self.view != View::Preview && !self.not_utf8 {
            actions.push(
                Button::new("json-format")
                    .ghost()
                    .xsmall()
                    .icon(Icons::Braces)
                    .label("Format")
                    .tooltip("Indent the JSON two spaces a level")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.reformat_json(Some(2), window, cx)),
                    )
                    .into_any_element(),
            );
            actions.push(
                Button::new("json-minify")
                    .ghost()
                    .xsmall()
                    .label("Minify")
                    .tooltip("Put the JSON on one line")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.reformat_json(None, window, cx)),
                    )
                    .into_any_element(),
            );
        }
        // The browser is a workspace's: not for a file shown alone.
        if text && self.kind == Kind::Html && self.asks {
            let path = self.absolute.clone();
            actions.push(
                Button::new("html-browser")
                    .ghost()
                    .xsmall()
                    .icon(Icons::Globe)
                    .label("Open in Browser")
                    .tooltip("Show the page in the workspace's browser")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(FileViewEvent::OpenInBrowser(path.clone()))
                    }))
                    .into_any_element(),
            );
        }
        if matches!(self.kind, Kind::Image | Kind::Video)
            && matches!(self.content, Content::Media(_))
        {
            let path = self.absolute.clone();
            actions.push(
                Button::new("edit-image")
                    .ghost()
                    .xsmall()
                    .icon(Icons::SlidersHorizontal)
                    .label("Edit")
                    .tooltip(ph_ui::tip(if self.kind == Kind::Video {
                        "Cut, speed up, mark up, crop or compress it in Studio, by hand or with an agent"
                    } else {
                        "Crop, mark up, resize or compress it in Studio, by hand or with an agent"
                    }))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(FileViewEvent::EditMedia(path.clone()))
                    }))
                    .into_any_element(),
            );
        }
        if opens_as_slides(&self.absolute) {
            let path = self.absolute.clone();
            actions.push(
                Button::new("open-as-slides")
                    .ghost()
                    .xsmall()
                    .icon(Icons::Presentation)
                    .label("Open as Slides")
                    .tooltip(ph_ui::tip(
                        "Make a deck from this file in Slides, to change it by hand or with an agent. The file itself stays as it is",
                    ))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(FileViewEvent::EditMedia(path.clone()))
                    }))
                    .into_any_element(),
            );
        }
        if matches!(self.content, Content::Media(_))
            && *self
                .opens_safely
                .get_or_init(|| ph_ui::platform::opens_safely(&self.absolute))
        {
            let path = self.absolute.clone();
            actions.push(
                Button::new("open-default-app")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ExternalLink)
                    .label("Open in Default App")
                    .on_click(move |_, _, cx| cx.open_with_system(&path))
                    .into_any_element(),
            );
        }
        actions
    }

    /// Cursor position, and the cursor line's last change when known.
    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let position = self.editor.read(cx).cursor_position();
        let line = position.line as usize;
        let blame = self
            .blame
            .as_ref()
            .and_then(|blamed| blamed.blame.get(line))
            .filter(|_| !self.dirty)
            .map(|blame| {
                if blame.uncommitted() {
                    "Not committed yet".to_string()
                } else {
                    format!(
                        "{}, {}: {}",
                        blame.author,
                        blame_view::date(blame.time),
                        blame.summary
                    )
                }
            });
        h_flex()
            .flex_none()
            .h_6()
            .px_3()
            .gap_3()
            .overflow_hidden()
            .whitespace_nowrap()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().flex_none().child(format!(
                "Ln {}, Col {}",
                line + 1,
                position.character + 1
            )))
            // Blame gives way to the counts on the right.
            .child(div().flex_1().min_w_0().truncate().children(blame))
            .when(self.problems.0 > 0, |this| {
                this.child(div().text_color(cx.theme().danger).child(format!(
                    "{} error{}",
                    self.problems.0,
                    if self.problems.0 == 1 { "" } else { "s" }
                )))
            })
            .when(self.problems.1 > 0, |this| {
                this.child(div().text_color(cx.theme().warning).child(format!(
                    "{} warning{}",
                    self.problems.1,
                    if self.problems.1 == 1 { "" } else { "s" }
                )))
            })
            .children(self.server_status(cx).map(|(label, tip, problem)| {
                use gpui_kit::StatefulInteractiveElement as _;
                // One that can be installed from here says so when pressed.
                let installs = !problem && self.missing_server_to_install(cx).is_some();
                div()
                    .id("language-server")
                    .flex_none()
                    .when(problem, |this| this.text_color(cx.theme().warning))
                    .child(label)
                    .when_some(tip, |this, tip| {
                        this.tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(ph_ui::tip(tip.clone()))
                                .build(window, cx)
                        })
                    })
                    .when(installs, |this| {
                        this.cursor_pointer()
                            .hover(|style| style.text_color(cx.theme().foreground))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.server_offered = !this.server_offered;
                                cx.notify();
                            }))
                    })
            }))
            .when(self.not_utf8, |this| {
                this.child(
                    div()
                        .text_color(cx.theme().warning)
                        .child("Not UTF-8: read-only"),
                )
            })
            .children(
                self.save_error
                    .clone()
                    .map(|error| div().text_color(cx.theme().danger).child(error)),
            )
            .when(self.restored, |this| {
                this.child(
                    div()
                        .text_color(cx.theme().warning)
                        .child("Restored unsaved changes"),
                )
                .child(
                    Button::new("discard-restored")
                        .ghost()
                        .xsmall()
                        .label("Discard")
                        .tooltip("Back to the file as saved")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.discard_restored(window, cx)),
                        ),
                )
            })
            .when(self.dirty && !self.restored, |this| this.child("Unsaved"))
    }

    /// The language server for this file and how it is doing, for the
    /// footer: its label, what the tooltip says, and whether it is a problem.
    fn server_status(&self, cx: &gpui_kit::App) -> Option<(String, Option<String>, bool)> {
        let spec = ph_lsp::servers::candidates(&self.absolute).next()?;
        let lsp = self.lsp.as_ref()?;
        Some(match lsp.read(cx).server_for(&self.absolute) {
            Some((name, ph_lsp::ServerStatus::Starting)) => {
                (format!("{name} starting…"), None, false)
            }
            Some((name, ph_lsp::ServerStatus::Ready)) => (name.to_string(), None, false),
            Some((name, ph_lsp::ServerStatus::Failed(reason))) => (
                format!("{name} failed"),
                Some(format!(
                    "{reason}\n\nTo install or repair it: {}\nGo to definition and references still work from the code index.",
                    spec.install
                )),
                true,
            ),
            None => (
                "No language server".to_string(),
                Some(format!(
                    "Errors, hover and completion come from {}. To install it: {}\nGo to definition and references work without it, from the code index.",
                    spec.name, spec.install
                )),
                false,
            ),
        })
    }

    /// The server this file's language would have, and the command that
    /// installs it, when there is such a command.
    fn missing_server(&self) -> Option<(&'static str, &'static str)> {
        ph_lsp::servers::candidates(&self.absolute)
            .find_map(|spec| Some((spec.name, spec.install_command()?)))
    }

    /// [`Self::missing_server`], while no server runs for the file.
    fn missing_server_to_install(
        &self,
        cx: &gpui_kit::App,
    ) -> Option<(&'static str, &'static str)> {
        let lsp = self.lsp.as_ref()?;
        if lsp.read(cx).server_for(&self.absolute).is_some() {
            return None;
        }
        self.missing_server()
    }

    /// The offer to install the file's language server, a line over the
    /// footer (which says *No language server*): what it is for, **Install** (its
    /// command, which the tooltip says, runs in the terminal) and a cross
    /// for not now.
    fn render_server_offer(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        if !self.server_offered {
            return None;
        }
        let (name, command) = self.missing_server_to_install(cx)?;
        Some(
            h_flex()
                .id("server-offer")
                .flex_none()
                .w_full()
                .gap_2()
                .px_3()
                .py_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(format!("Install the {name} language server?")),
                )
                .child(
                    Button::new("server-install")
                        .primary()
                        .xsmall()
                        .label("Install")
                        .tooltip(format!(
                            "For errors, hover and completion. Runs in the terminal: {command}"
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            crate::server_offer::answered(name);
                            this.server_offered = false;
                            cx.emit(FileViewEvent::InstallServer { name, command });
                            this.await_server(cx);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("server-not-now")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("Not now")
                        .accessibility_label("Not now")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            crate::server_offer::answered(name);
                            this.server_offered = false;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// The server is being installed: looked for every few seconds for a
    /// few minutes, and the file is opened on it once it is there, so
    /// errors and hover come without opening the file again.
    fn await_server(&mut self, cx: &mut Context<Self>) {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(4);
        const LOOKS: usize = 90;
        let path = self.absolute.clone();
        self._server_wait = Some(cx.spawn(async move |this, cx| {
            for _ in 0..LOOKS {
                cx.background_executor().timer(EVERY).await;
                let (looked, file) = (cx.background_executor().clone(), path.clone());
                let found = looked
                    .spawn(async move { ph_lsp::servers::find(&file).is_some() })
                    .await;
                if !found {
                    continue;
                }
                _ = this.update(cx, |this, cx| {
                    if this.content == Content::Text {
                        let text = this.editor.read(cx).value().to_string();
                        this.attach_lsp(&text, cx);
                        cx.notify();
                    }
                });
                break;
            }
        }));
    }

    /// Closes the file on its language server (the tab is going away).
    pub fn detach_lsp(&mut self, cx: &mut Context<Self>) {
        if let Some(lsp) = self.lsp.take() {
            lsp.update(cx, |lsp, _| lsp.close(&self.absolute));
        }
    }
}

/// The identifier around `offset`, to start a rename with.
fn word_at(text: &str, offset: usize) -> String {
    let offset = offset.min(text.len());
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map(|(i, _)| i)
        .unwrap_or(offset);
    let end = text[offset..]
        .char_indices()
        .find(|(_, c)| !is_word(*c))
        .map(|(i, _)| offset + i)
        .unwrap_or(text.len());
    text[start..end].to_string()
}

/// Whether `path` is a PowerPoint deck or template in a build that makes
/// Slides (decks, kept with the artifacts) from one.
pub(crate) fn opens_as_slides(path: &std::path::Path) -> bool {
    use ph_brand::{Feature, enabled};
    enabled(Feature::Presentations)
        && enabled(Feature::Artifacts)
        && path
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .is_some_and(|extension| extension == "pptx" || extension == "potx")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_to_lines_on_the_host() {
        let repo = |host: &str| ph_git::remote::HostedRepo {
            remote: "origin".into(),
            host: host.into(),
            owner: "acme".into(),
            name: "app".into(),
        };
        assert_eq!(
            line_link(&repo("github.com"), "abc", "docs/My #1 Notes.md", 3, 5),
            "https://github.com/acme/app/blob/abc/docs/My%20%231%20Notes.md#L3-L5"
        );
        assert_eq!(
            line_link(&repo("gitlab.com"), "abc", "a.rs", 7, 7),
            "https://gitlab.com/acme/app/-/blob/abc/a.rs#L7"
        );
    }

    #[test]
    fn finds_the_word_at_the_cursor() {
        assert_eq!(word_at("let total_count = 1;", 6), "total_count");
        assert_eq!(word_at("a.b", 0), "a");
        assert_eq!(word_at("  ", 1), "");
    }

    #[test]
    fn asks_name_the_code_and_its_lines() {
        let mut ask = Ask {
            relative: "src/app.py".into(),
            lines: (10, 14),
            code: "def total(values):\n    return sum(values)\n".into(),
            language: "py".into(),
            intent: AskIntent::Explain,
        };
        assert_eq!(ask.label(), "src/app.py:10-14");
        assert_eq!(ask.title(), "Explain src/app.py:10-14");
        assert_eq!(
            ask.attachment_text(),
            "`src/app.py:10-14`:\n```py\ndef total(values):\n    return sum(values)\n```"
        );
        let prompt = ask.prompt().unwrap();
        assert!(prompt.contains("`src/app.py:10-14`") && prompt.contains("this codebase"));

        ask.lines = (3, 3);
        ask.intent = AskIntent::Custom;
        assert_eq!(ask.label(), "src/app.py:3");
        assert_eq!(ask.title(), "Ask src/app.py:3");
        assert_eq!(
            ask.prompt(),
            None,
            "a custom question is the user's to type"
        );
        ask.intent = AskIntent::FindBugs;
        assert!(ask.prompt().unwrap().contains("Do not edit files"));
    }

    #[test]
    fn language_comes_from_extension_or_name() {
        assert_eq!(language_for("src/main.rs"), "rs");
        assert_eq!(language_for("Makefile"), "Makefile");
        assert_eq!(language_for("web/App.TSX"), "tsx");
    }

    #[test]
    fn only_marks_on_laid_out_rows_are_painted() {
        let marks = [
            (2, LineChange::Added),
            (40, LineChange::Modified),
            (59, LineChange::Added),
            (60, LineChange::Added),
            (100, LineChange::Deleted),
        ];
        // Scrolled down: the mark near the top is not among them.
        assert_eq!(marks_on_rows(&marks, &(30..60), 100), &marks[1..3]);
        assert_eq!(marks_on_rows(&marks, &(3..30), 100), &[]);
        // Lines deleted at the end show under the last line.
        assert_eq!(marks_on_rows(&marks, &(70..100), 100), &marks[4..]);
        assert_eq!(marks_on_rows(&marks, &(0..0), 0), &[]);
    }

    #[test]
    fn binary_and_large_files_are_refused() {
        let dir = std::env::temp_dir().join(format!("ph-fileview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("blob.bin");
        std::fs::write(&binary, [1u8, 0, 2]).unwrap();
        assert_eq!(read_text(&binary), Err(Content::Binary));
        let text = dir.join("note.txt");
        std::fs::write(&text, "hello").unwrap();
        assert_eq!(read_text(&text).unwrap(), ("hello".to_string(), false));
        let latin1 = dir.join("latin1.txt");
        std::fs::write(&latin1, b"caf\xe9").unwrap();
        assert_eq!(
            read_text(&latin1).unwrap(),
            ("caf\u{fffd}".to_string(), true)
        );
        // Not a file with an end: never read (a folder here; a device or a
        // pipe is refused by the same test).
        assert_eq!(
            read_text(&dir),
            Err(Content::Failed("Not a regular file".into()))
        );
        #[cfg(unix)]
        {
            let device = dir.join("zero.txt");
            let _ = std::fs::remove_file(&device);
            std::os::unix::fs::symlink("/dev/zero", &device).unwrap();
            assert_eq!(
                read_text(&device),
                Err(Content::Failed("Not a regular file".into()))
            );
        }
    }
}

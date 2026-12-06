//! The Git tab. **Changes**: the commit box, merge conflicts and the list of
//! unstaged files, with their changes in one diff beside it (see [`review`]).
//! **History**: commits with a graph. **Stashes**.
//!
//! **Keep** stages a file or a hunk (it leaves this list and is ready to
//! commit). **Discard** reverts it in the working tree; the last discards
//! can be undone from the header, since the reverted text exists nowhere
//! else.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::ContextMenuExt as _,
    notification::Notification,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div,
};
use ph_files::{FilesChanged, ProjectWatcher};
use ph_ui::{EmptyState, Icons};

use ph_git::{self as git, ApplyMode, FileChange, WorkingChanges};

use crate::change_tree::{self, TreeRow};
use crate::commit_box::{CommitBox, Writer};
use crate::conflict_view::{ConflictEvent, ConflictView};
use crate::history_view::HistoryView;
use crate::repo::Repo;
use crate::stash_view::StashView;

mod review;

/// How many discards can be undone (each a click: a hunk, a file or a
/// folder, whatever its size).
const UNDO_DEPTH: usize = 20;

/// The Git pane shows the diff beside the list of files from this width
/// (pixels at the default interface size); narrower, under it.
const REVIEW_BESIDE: f32 = 720.;

#[derive(Debug, Clone)]
pub enum ChangesPanelEvent {
    /// Open this project-relative file in the editor at a 0-based line.
    OpenFile { path: String, line: u32 },
    /// Give the review notes (as one message) to the chat in front.
    SendNotes(String),
    /// Have an agent review the changes before they are pushed; its
    /// findings come back as notes on the lines.
    ReviewChanges,
    /// Have an agent explain the changes in plain words; what it writes is
    /// shown in place of the diff (see [`ChangesPanel::set_explanation`]).
    ExplainChanges,
    /// The working tree was read and is not as it was.
    ChangesRead,
    /// History shows this commit (its id and first line), or none now: its
    /// explanation can be given with
    /// [`ChangesPanel::set_commit_explanation`].
    CommitShown(Option<(String, String)>),
}

/// What the pane beside the list of changes shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The diff.
    Changes,
    /// What an agent's review found, each finding in full.
    Findings,
    /// The changes told in plain words.
    Explanation,
}

enum State {
    Loading,
    NotRepository,
    /// Shared: each row drawn reads it without copying every diff.
    Loaded(std::rc::Rc<WorkingChanges>),
    Failed(SharedString),
}

/// A row of the changes list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// The commit box, conflicts, the summary and the notes bar.
    Top,
    /// A folder of View as Tree (an index into the panel's `tree`).
    Folder(usize),
    File(usize),
    /// The new files.
    Untracked,
}

/// The views of the Git tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitView {
    Changes,
    /// What the branch changed against its base.
    Branch,
    History,
    Stashes,
}

impl GitView {
    pub fn label(self) -> &'static str {
        match self {
            GitView::Changes => "Changes",
            GitView::Branch => "Branch",
            GitView::History => "History",
            GitView::Stashes => "Stashes",
        }
    }
}

pub struct ChangesPanel {
    root: PathBuf,
    state: State,
    repo: Entity<Repo>,
    view: GitView,
    commit_box: Entity<CommitBox>,
    history: Option<Entity<HistoryView>>,
    stashes: Option<Entity<StashView>>,
    /// The file whose conflicts are being resolved.
    conflict: Option<Entity<ConflictView>>,
    writer: Option<Writer>,
    /// The changes drawn beside the list, and what was picked and ticked
    /// there.
    review: review::Review,
    /// The changes explained in plain words, as whoever shows the panel
    /// gives it (this crate knows no agents); `None` where the build has no
    /// explanations, and then nothing here offers one.
    explanation: Option<gpui_kit::AnyView>,
    /// What the pane beside the list shows: the diff, or in its place the
    /// review's findings or the explanation.
    reading: Reading,
    /// What an agent's review of the changes found, read in full under
    /// *Findings* (each is also a note on its line).
    findings: Vec<crate::notes::ReviewFinding>,
    /// The agent *Review* and *Explain* run with, by name (the one chats
    /// start with), as whoever shows the panel says it.
    agent: Option<SharedString>,
    /// The pane has the room to show the diff beside the list (under it
    /// otherwise); not known until it was drawn once.
    wide: Option<bool>,
    /// What each discard reverted, newest last: its patches in the order
    /// they were applied.
    undo: Vec<Vec<String>>,
    /// A refresh was asked for while one was running.
    refresh_again: bool,
    /// Review notes on changed lines, waiting to go to a chat.
    notes: Vec<crate::notes::Note>,
    /// The changes as a list drawn only where it shows (see [`Row`]). Many
    /// changed files with long diffs would otherwise be drawn whole on
    /// every frame.
    list: gpui_kit::ListState,
    list_rows: Vec<Row>,
    /// View as Tree's folders and files, for the rows that point into it.
    tree: Vec<TreeRow>,
    /// The pane is too narrow for the list header's button names: icons
    /// only.
    narrow: bool,
    /// Folders folded in View as Tree (new files' with a `new:` prefix).
    folded: HashSet<String>,
    /// The branch against its base while the Branch view shows (`None`
    /// inside: there is no base, or this is it).
    branch: Option<Result<Option<BranchShown>, SharedString>>,
    _branch_task: Option<Task<()>>,
    _refresh: Option<Task<()>>,
    /// How closely the panel is looked at, for how often it reads Git.
    attention: Attention,
    /// Files changed since the last read began.
    stale: bool,
    /// The next read of a panel only glanced at.
    _glance: Option<Task<()>>,
    _subscription: Subscription,
}

/// The branch's changes against its base, read and laid out for the
/// Branch view.
struct BranchShown {
    base: String,
    fork: String,
    files: usize,
    added: usize,
    removed: usize,
    diffs: crate::diff_list::Diffs,
    /// The summary, then the diffs (see [`crate::diff_list`]).
    list: gpui_kit::ListState,
}

/// How closely the panel is looked at. Reading the working tree is three
/// `git` runs, one of them a whole `git diff`: while an agent works, files
/// change many times a second, and a panel nobody sees must not read Git
/// each time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attention {
    /// On screen: read on every change.
    Shown,
    /// Only its count shows (on the tool's icon): read every few seconds.
    Glance,
    /// Its workspace is not on screen: read when it is again.
    Away,
}

/// How often a panel only glanced at reads Git.
const GLANCE_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

impl EventEmitter<ChangesPanelEvent> for ChangesPanel {}

impl ChangesPanel {
    pub fn new(
        watcher: &Entity<ProjectWatcher>,
        repo: Entity<Repo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let root = watcher.read(cx).root().to_path_buf();
        let subscription = cx.subscribe(watcher, |this, _, _: &FilesChanged, cx| {
            this.files_changed(cx)
        });
        // The repository's state (conflicts, staged files) is in the list's
        // first row; it is measured again when that changes.
        cx.observe(&repo, |this, _, cx| {
            this.list.remeasure_items(0..1);
            cx.notify()
        })
        .detach();
        let commit_box = cx.new(|cx| CommitBox::new(repo.clone(), window, cx));
        // The commit box grows with its message and the staged files.
        cx.observe(&commit_box, |this, _, cx| {
            this.list.remeasure_items(0..1);
            cx.notify()
        })
        .detach();
        let mut panel = Self {
            root,
            state: State::Loading,
            repo,
            view: GitView::Changes,
            commit_box,
            history: None,
            stashes: None,
            conflict: None,
            writer: None,
            review: review::Review::new(cx),
            explanation: None,
            reading: Reading::Changes,
            findings: Vec::new(),
            agent: None,
            wide: None,
            undo: Vec::new(),
            refresh_again: false,
            notes: Vec::new(),
            list: gpui_kit::ListState::new(0, gpui_kit::ListAlignment::Top, gpui_kit::px(800.)),
            list_rows: Vec::new(),
            tree: Vec::new(),
            narrow: false,
            folded: HashSet::new(),
            branch: None,
            _branch_task: None,
            _refresh: None,
            attention: Attention::Shown,
            stale: false,
            _glance: None,
            _subscription: subscription,
        };
        panel.refresh(cx);
        panel
    }

    /// Says how closely the panel is looked at now. Coming back to one
    /// whose files changed meanwhile reads them.
    pub fn set_attention(&mut self, attention: Attention, cx: &mut Context<Self>) {
        if self.attention == attention {
            return;
        }
        self.attention = attention;
        if attention != Attention::Away && self.stale {
            self._glance = None;
            self.refresh(cx);
        }
    }

    /// Files changed on disk (or may have): read now, soon or later, by
    /// how closely the panel is looked at.
    pub fn files_changed(&mut self, cx: &mut Context<Self>) {
        match self.attention {
            Attention::Shown => self.refresh(cx),
            Attention::Away => self.stale = true,
            Attention::Glance => {
                self.stale = true;
                if self._glance.is_none() {
                    self._glance = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(GLANCE_EVERY).await;
                        _ = this.update(cx, |this, cx| {
                            this._glance = None;
                            if this.stale && this.attention != Attention::Away {
                                this.refresh(cx);
                            }
                        });
                    }));
                }
            }
        }
    }

    /// Number of changed files, for the tab badge.
    pub fn change_count(&self) -> usize {
        match &self.state {
            State::Loaded(changes) => changes.files.len() + changes.untracked.len(),
            _ => 0,
        }
    }

    /// Re-reads `git diff`; a refresh already running is replaced.
    /// Re-reads the working tree. While a read is running, further requests
    /// are folded into one more read after it, so a burst of file events
    /// never cancels work that is almost done (and never starves).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self._refresh.is_some() {
            self.refresh_again = true;
            return;
        }
        self.stale = false;
        let root = self.root.clone();
        self._refresh = Some(cx.spawn(async move |this, cx| {
            loop {
                let root = root.clone();
                let result = cx
                    .background_spawn(async move {
                        if !git::is_repository(&root) {
                            return Ok(None);
                        }
                        git::working_changes(&root).map(Some)
                    })
                    .await;
                let again = this.update(cx, |this, cx| {
                    // The same changes as before (a file saved as it was,
                    // one Git ignores): nothing to measure or draw again.
                    let same = matches!(
                        (&this.state, &result),
                        (State::Loaded(known), Ok(Some(read))) if **known == *read
                    );
                    if !same {
                        this.state = match result {
                            Ok(Some(changes)) => State::Loaded(std::rc::Rc::new(changes)),
                            Ok(None) => State::NotRepository,
                            Err(err) => State::Failed(format!("{err:#}").into()),
                        };
                        this.sync_rows();
                        this.changes_read(cx);
                        cx.emit(ChangesPanelEvent::ChangesRead);
                        cx.notify();
                    }
                    std::mem::take(&mut this.refresh_again)
                });
                if !again.unwrap_or(false) {
                    break;
                }
                // Files still changing: a breath between reads, so Git
                // does not run without pause while an agent writes.
                cx.background_executor().timer(crate::repo::SETTLE).await;
            }
            _ = this.update(cx, |this, _| this._refresh = None);
        }));
    }

    fn file(&self, ix: usize) -> Option<&FileChange> {
        match &self.state {
            State::Loaded(changes) => changes.files.get(ix),
            _ => None,
        }
    }

    /// Runs a git change in the background, then refreshes.
    fn run(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&std::path::Path) -> anyhow::Result<()> + Send + 'static,
    ) {
        let root = self.root.clone();
        let task = cx.background_spawn(async move { work(&root) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                if let Err(err) = result {
                    window.push_notification(Notification::error(format!("{err:#}")), cx);
                }
                // What the user did shows in the diff at once.
                this.review.follow = true;
                this.refresh(cx);
            });
        })
        .detach();
    }

    fn keep_hunk(
        &mut self,
        file_ix: usize,
        hunk_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(patch) = self.file(file_ix).and_then(|file| file.hunk_patch(hunk_ix)) else {
            return;
        };
        self.run(window, cx, move |root| {
            git::apply(root, &patch, ApplyMode::Stage)
        });
    }

    fn discard_hunk(
        &mut self,
        file_ix: usize,
        hunk_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(patch) = self.file(file_ix).and_then(|file| file.hunk_patch(hunk_ix)) else {
            return;
        };
        self.discard(vec![patch], window, cx);
    }

    fn keep_path(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run(window, cx, move |root| git::stage_path(root, &path));
    }

    /// Keeps changed files `paths` (a folder's, in View as Tree).
    fn keep_files(&mut self, paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.run(window, cx, move |root| {
            for path in &paths {
                git::stage_path(root, path)?;
            }
            Ok(())
        });
    }

    /// Adds `path` to the repository's `.gitignore`.
    fn add_to_gitignore(
        &mut self,
        path: String,
        folder: bool,
        tracked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.root.clone();
        let shown = path.clone();
        let task = cx.background_spawn(async move { git::add_to_gitignore(&root, &path, folder) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                let note = match result {
                    Ok(true) if tracked => Notification::info(format!(
                        "Added {shown} to .gitignore. Git still tracks it: it stays in the changes until it is removed from Git (git rm --cached)."
                    )),
                    Ok(true) => Notification::success(format!("Added {shown} to .gitignore.")),
                    Ok(false) => Notification::info(format!("{shown} is in .gitignore already.")),
                    Err(err) => Notification::error(format!("Could not add to .gitignore: {err:#}")),
                };
                window.push_notification(note, cx);
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Discards the changes of files `paths`, as they are now: a menu
    /// opened before the list changed still names the right files.
    fn discard_files(&mut self, paths: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let patches: Vec<String> = paths
            .iter()
            .filter_map(|path| self.file(self.file_ix(path)?))
            .flat_map(|file| {
                // From the last hunk up, so earlier hunks' line numbers
                // stay valid.
                (0..file.hunks.len())
                    .rev()
                    .filter_map(|ix| file.hunk_patch(ix))
            })
            .collect();
        self.discard(patches, window, cx);
    }

    /// Reverts `patches` in the working tree, in this order; what was
    /// reverted is one step of Undo discard.
    fn discard(&mut self, patches: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if patches.is_empty() {
            return;
        }
        let root = self.root.clone();
        let task = cx.background_spawn(async move {
            let mut done = Vec::new();
            for patch in patches {
                if let Err(err) = git::apply(&root, &patch, ApplyMode::Discard) {
                    return (done, Some(err));
                }
                done.push(patch);
            }
            (done, None)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (done, err) = task.await;
            _ = this.update_in(cx, |this, window, cx| {
                // Only what was reverted: undoing a patch that was not
                // would add its lines a second time.
                if !done.is_empty() {
                    this.undo.push(done);
                    if this.undo.len() > UNDO_DEPTH {
                        this.undo.remove(0);
                    }
                }
                if let Some(err) = err {
                    window.push_notification(Notification::error(format!("{err:#}")), cx);
                }
                this.review.follow = true;
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Brings back what the last discard reverted.
    fn undo_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(patches) = self.undo.pop() else {
            return;
        };
        self.run(window, cx, move |root| {
            for patch in &patches {
                git::apply(root, patch, ApplyMode::Restore)?;
            }
            Ok(())
        });
    }

    // ---- Rendering -----------------------------------------------------------

    /// Lets an agent write commit messages and merge conflicts.
    pub fn set_writer(&mut self, writer: Writer, cx: &mut Context<Self>) {
        self.commit_box
            .update(cx, |commit_box, _| commit_box.set_writer(writer.clone()));
        self.writer = Some(writer);
    }

    /// Says which agent *Review* and *Explain* run with, so their buttons
    /// can name it.
    pub fn set_agent_name(&mut self, name: impl Into<SharedString>, cx: &mut Context<Self>) {
        let name = name.into();
        if self.agent.as_ref() != Some(&name) {
            self.agent = Some(name);
            cx.notify();
        }
    }

    /// Gives the view that explains the changes in plain words: it shows
    /// in place of the diff when asked for (*Explain*, or the switch over
    /// the diff). With `None` the panel offers no explanations.
    pub fn set_explanation(&mut self, view: Option<gpui_kit::AnyView>, cx: &mut Context<Self>) {
        if view.is_none() && self.reading == Reading::Explanation {
            self.reading = Reading::Changes;
        }
        self.explanation = view;
        if let Some(history) = &self.history {
            let explains = self.explanation.is_some();
            history.update(cx, |history, cx| history.set_explains(explains, cx));
        }
        self.list.remeasure_items(0..1);
        cx.notify();
    }

    /// Shows the explanation of the changes in place of their diff.
    pub fn show_explanation(&mut self, cx: &mut Context<Self>) {
        if self.explanation.is_some() {
            self.view = GitView::Changes;
            self.branch = None;
            self._branch_task = None;
            self.reading = Reading::Explanation;
            cx.notify();
        }
    }

    /// Gives the view that explains commit `sha`, for History to show with
    /// it (asked for with [`ChangesPanelEvent::CommitShown`]).
    pub fn set_commit_explanation(
        &mut self,
        sha: &str,
        view: gpui_kit::AnyView,
        explain: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(history) = &self.history {
            history.update(cx, |history, cx| {
                history.set_explanation(sha, view, explain, cx)
            });
        }
    }

    pub fn show_view(&mut self, view: GitView, window: &mut Window, cx: &mut Context<Self>) {
        self.view = view;
        if view != GitView::Branch {
            // A branch's diff can be large; it is read again when shown.
            self.branch = None;
            self._branch_task = None;
        }
        match view {
            GitView::History if self.history.is_none() => {
                let (repo, writer) = (self.repo.clone(), self.writer.clone());
                let explains = self.explanation.is_some();
                let history = cx.new(|cx| {
                    let mut history = HistoryView::new(repo, cx);
                    history.set_writer(writer);
                    history.set_explains(explains, cx);
                    history
                });
                cx.subscribe(
                    &history,
                    |_, _, event: &crate::history_view::CommitShown, cx| {
                        cx.emit(ChangesPanelEvent::CommitShown(event.0.clone()))
                    },
                )
                .detach();
                self.history = Some(history);
            }
            GitView::Stashes if self.stashes.is_none() => {
                let repo = self.repo.clone();
                self.stashes = Some(cx.new(|cx| StashView::new(repo, window, cx)));
            }
            GitView::Branch => self.load_branch(cx),
            _ => {}
        }
        cx.notify();
    }

    /// Reads the branch's changes against its base, and lays out their
    /// rows, off the UI thread.
    fn load_branch(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let read = cx.background_spawn(async move {
            let branch = git::diff::branch_changes(&root)?;
            anyhow::Ok(branch.map(|branch| {
                let added = branch.files.iter().map(FileChange::added).sum();
                let removed = branch.files.iter().map(FileChange::removed).sum();
                let diffs = crate::diff_list::Diffs::build(&branch.files);
                (
                    branch.base,
                    branch.fork,
                    branch.files.len(),
                    added,
                    removed,
                    diffs,
                )
            }))
        });
        self._branch_task = Some(cx.spawn(async move |this, cx| {
            let result = read
                .await
                .map_err(|err| SharedString::from(format!("{err:#}")));
            _ = this.update(cx, |this, cx| {
                // Compared again: the place read stays where it was.
                let was = match &this.branch {
                    Some(Ok(Some(shown))) => Some(shown.list.logical_scroll_top()),
                    _ => None,
                };
                this.branch = Some(result.map(|read| {
                    read.map(|(base, fork, files, added, removed, diffs)| {
                        let list = gpui_kit::ListState::new(
                            1 + diffs.len(),
                            gpui_kit::ListAlignment::Top,
                            gpui_kit::px(800.),
                        );
                        if let Some(was) = was {
                            list.scroll_to(was);
                        }
                        BranchShown {
                            base,
                            fork,
                            files,
                            added,
                            removed,
                            diffs,
                            list,
                        }
                    })
                }));
                cx.notify();
            });
        }));
    }

    fn render_branch(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.branch {
            None => div().into_any_element(),
            Some(Err(err)) => EmptyState::new("Could not compare the branch")
                .icon(IconName::CircleAlert)
                .description(err.clone())
                .into_any_element(),
            Some(Ok(None)) => EmptyState::new("Nothing to compare")
                .icon(Icons::GitBranch)
                .description(
                    "This is the default branch, or the repository has none to compare with.",
                )
                .into_any_element(),
            Some(Ok(Some(branch))) => {
                // Drawn only where it shows (see `diff_list`).
                let entity = cx.entity().downgrade();
                div()
                    .relative()
                    .size_full()
                    .child(
                        gpui_kit::list(branch.list.clone(), move |ix, _, cx| {
                            entity
                                .update(cx, |this, cx| this.render_branch_item(ix, cx))
                                .unwrap_or_else(|_| div().into_any_element())
                        })
                        .size_full(),
                    )
                    .vertical_scrollbar(&branch.list)
                    .into_any_element()
            }
        }
    }

    /// The Branch view's row `ix`: the summary, then the files' diffs.
    fn render_branch_item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(Ok(Some(branch))) = &self.branch else {
            return div().into_any_element();
        };
        if ix > 0 {
            return div()
                .px_2()
                .when(ix == branch.diffs.len(), |this| this.pb_3())
                .child(branch.diffs.render_item("branch", ix - 1, cx))
                .into_any_element();
        }
        v_flex()
            .px_2()
            .pb_2()
            .gap_2()
            .child(
                h_flex()
                    .px_1()
                    .pt_2()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(div().flex_1().child(format!(
                        "{} files against {} (since {})",
                        branch.files, branch.base, branch.fork
                    )))
                    .child(change_counts(branch.added, branch.removed, cx))
                    .child(
                        Button::new("refresh-branch")
                            .ghost()
                            .xsmall()
                            .icon(IconName::RefreshCw)
                            .tooltip("Compare again")
                            .accessibility_label("Compare again")
                            .on_click(cx.listener(|this, _, _, cx| this.load_branch(cx))),
                    ),
            )
            .when(branch.diffs.is_empty(), |this| {
                this.child(
                    div()
                        .px_1()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("No commits beyond the base yet."),
                )
            })
            .into_any_element()
    }

    fn open_conflict(&mut self, path: String, cx: &mut Context<Self>) {
        let (repo, writer) = (self.repo.clone(), self.writer.clone());
        let view = cx.new(|cx| ConflictView::new(repo, path, writer, cx));
        cx.subscribe(&view, |this, _, event: &ConflictEvent, cx| match event {
            ConflictEvent::Close => {
                this.conflict = None;
                cx.notify();
            }
        })
        .detach();
        self.conflict = Some(view);
        cx.notify();
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.change_count();
        let panel = cx.entity().downgrade();
        let tab = |view: GitView, icon: Icons| {
            let panel = panel.clone();
            let label = match view {
                GitView::Changes if count > 0 => format!("Changes {count}"),
                view => view.label().to_string(),
            };
            // The id as before (automation and tests find the tabs by it).
            ph_ui::PillTab::new(format!("git-view-{label}"), label, move |window, cx| {
                _ = panel.update(cx, |this, cx| this.show_view(view, window, cx));
            })
            .name(view.label())
            .icon(icon)
            .selected(self.view == view)
        };
        // In a narrow column the tabs not in front fold to their icons.
        div().flex_none().px_2().pt_2().child(ph_ui::PillTabs::new(
            "git-views",
            vec![
                tab(GitView::Changes, Icons::GitCompare),
                tab(GitView::Branch, Icons::GitBranch),
                tab(GitView::History, Icons::Clock),
                tab(GitView::Stashes, Icons::Layers),
            ],
        ))
    }

    /// Conflicted files and the operation in progress (merge, rebase…).
    fn render_conflicts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let repo = self.repo.read(cx);
        let operation = repo.operation();
        let conflicted = repo
            .status()
            .map(|status| status.conflicted.clone())
            .unwrap_or_default();
        if operation.is_none() && conflicted.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .mx_3()
                .mt_3()
                .p_2()
                .gap_1()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().warning.opacity(0.6))
                .bg(cx.theme().warning.opacity(0.08))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .small()
                                .text_color(cx.theme().warning),
                        )
                        .child(div().flex_1().text_sm().child(
                            match (operation, conflicted.len()) {
                                (Some(op), 0) => {
                                    format!("A {op} is in progress. Commit to finish it.")
                                }
                                (Some(op), n) => format!(
                                    "{n} conflicted file{} in this {op}",
                                    if n == 1 { "" } else { "s" }
                                ),
                                (None, n) => {
                                    format!("{n} conflicted file{}", if n == 1 { "" } else { "s" })
                                }
                            },
                        ))
                        .when(operation.is_some(), |this| {
                            this.child(
                                Button::new("abort-operation")
                                    .xsmall()
                                    .ghost()
                                    .label("Abort")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.repo.update(cx, |repo, cx| {
                                            repo.run(
                                                "Aborting",
                                                |root| {
                                                    git::conflicts::abort(root)
                                                        .map(|_| "Aborted".into())
                                                },
                                                cx,
                                            )
                                        })
                                    })),
                            )
                        }),
                )
                .children(conflicted.into_iter().enumerate().map(|(ix, path)| {
                    let open = path.clone();
                    h_flex()
                        .id(("conflict-file", ix))
                        .gap_1p5()
                        .px_1()
                        .py_0p5()
                        .rounded(cx.theme().radius)
                        .cursor_pointer()
                        .hover(|style| style.bg(cx.theme().list_hover))
                        .text_sm()
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open_conflict(open.clone(), cx)),
                        )
                        .child(ph_ui::file_icon_element(&path, ph_ui::rems_from_px(14.)))
                        .child(div().flex_1().truncate().child(path))
                        .child(div().text_xs().text_color(cx.theme().info).child("Resolve"))
                }))
                .into_any_element(),
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Who reviews and explains, when the panel was told.
        let agent = self.agent.clone().unwrap_or_else(|| "An agent".into());
        let summary = match &self.state {
            State::Loaded(changes) => {
                let added: usize = changes.files.iter().map(FileChange::added).sum();
                let removed: usize = changes.files.iter().map(FileChange::removed).sum();
                let files = changes.files.len() + changes.untracked.len();
                let mut text = format!("{files} changed · +{added} −{removed}");
                if changes.staged_files > 0 {
                    text.push_str(&format!(" · {} kept", changes.staged_files));
                }
                let (viewed, _) = self.viewed_count();
                if viewed > 0 {
                    text.push_str(&format!(" · {viewed} viewed"));
                }
                text
            }
            _ => String::new(),
        };
        let narrow = self.narrow;
        h_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_2()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().flex_1().min_w_0().truncate().child(summary))
            .when(matches!(&self.state, State::Loaded(changes) if !changes.files.is_empty() || !changes.untracked.is_empty()), |this| {
                this.child(
                    Button::new("review-changes")
                        .ghost()
                        .xsmall()
                        .icon(ph_ui::Icons::Sparkles)
                        .when(!narrow, |this| this.label("Review"))
                        .accessibility_label("Review")
                        .tooltip(ph_ui::tip(format!(
                            "{}{agent} reviews these changes before you push; what it finds is listed here and noted on the lines",
                            if narrow { "Review: " } else { "" }
                        )))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ChangesPanelEvent::ReviewChanges))),
                )
                .when(self.explanation.is_some(), |this| {
                    this.child(
                        Button::new("explain-changes")
                            .ghost()
                            .xsmall()
                            .icon(ph_ui::Icons::MessageSquare)
                            .when(!narrow, |this| this.label("Explain"))
                            .accessibility_label("Explain")
                            .tooltip(ph_ui::tip(format!(
                                "{}{agent} tells you in plain words what these changes do, how it worked before and why, before you commit",
                                if narrow { "Explain: " } else { "" }
                            )))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reading = Reading::Explanation;
                                cx.emit(ChangesPanelEvent::ExplainChanges);
                                cx.notify();
                            })),
                    )
                })
            })
            .when(!self.undo.is_empty(), |this| {
                this.child(
                    Button::new("undo-discard")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Undo2)
                        .when(!narrow, |this| this.label("Undo discard"))
                        .when(narrow, |this| this.tooltip("Undo discard"))
                        .accessibility_label("Undo discard")
                        .on_click(cx.listener(|this, _, window, cx| this.undo_discard(window, cx))),
                )
            })
            .child({
                let tree = as_tree();
                Button::new("changes-view-as")
                    .ghost()
                    .xsmall()
                    .icon(if tree { Icons::List } else { Icons::ListTree })
                    .tooltip(if tree { "View as List" } else { "View as Tree" })
                    .accessibility_label(if tree { "View as List" } else { "View as Tree" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        AS_TREE.store(!as_tree(), Ordering::Relaxed);
                        this.sync_rows();
                        cx.notify();
                    }))
            })
            .child(
                Button::new("refresh-changes")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RefreshCw)
                    .tooltip("Refresh")
                    .accessibility_label("Refresh changes")
                    .on_click(cx.listener(|this, _, _, cx| {
                        // Asked for: the diff follows, also when the read
                        // finds the list as it was.
                        this.review.follow = true;
                        this.refresh(cx);
                        if this.review.stale {
                            this.load_review(cx);
                        }
                    })),
            )
    }

    fn render_file(&self, ix: usize, file: &FileChange, cx: &mut Context<Self>) -> AnyElement {
        // In View as Tree, files sit under their folder and need no path.
        let depth = self.tree.iter().find_map(|row| match row {
            TreeRow::File { ix: at, depth } if *at == ix => Some(*depth),
            _ => None,
        });
        let viewed = self.is_viewed(&file.path);
        let selected = self.review.selected.as_deref() == Some(file.path.as_str());
        let path = file.path.clone();
        let diff_path = file.path.clone();
        let kind = file.kind();
        let open_path = file.path.clone();
        let (dir, name) = match file.path.rsplit_once('/') {
            Some((dir, name)) => (format!("{dir}/"), name.to_string()),
            None => (String::new(), file.path.clone()),
        };
        let group = SharedString::from(format!("change-file-{ix}"));

        v_flex()
            .flex_none()
            .child(
                h_flex()
                    // By its path: a list position would name another file
                    // once the list changes.
                    .id(SharedString::from(format!("change-file-{}", file.path)))
                    .aria_label(file.path.clone())
                    .test_support()
                    .group(group.clone())
                    .h(ph_theme::dense(1.75, cx))
                    .px_1p5()
                    .when_some(depth, |this, depth| this.pl(tree_indent(depth)))
                    .gap_1p5()
                    .rounded(cx.theme().radius)
                    .cursor_pointer()
                    .map(|this| {
                        if selected {
                            this.bg(cx.theme().list_active)
                        } else {
                            this.hover(|style| style.bg(cx.theme().list_hover))
                        }
                    })
                    // The row shows the file's changes in the diff beside
                    // the list; the tick says they were looked at.
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.select_file(diff_path.clone(), cx)),
                    )
                    .child(viewed_tick(
                        SharedString::from(format!("viewed-{}", file.path)),
                        path,
                        viewed,
                        cx.weak_entity(),
                    ))
                    .child({
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .text_sm()
                            .child(ph_ui::file_icon_element(&name, ph_ui::rems_from_px(14.)))
                            .child(
                                div()
                                    .flex_none()
                                    .when(kind == git::ChangeKind::Deleted, |this| {
                                        this.line_through()
                                    })
                                    .child(name),
                            )
                            .when(depth.is_none(), |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(dir),
                                )
                            })
                    })
                    .child(change_counts(file.added(), file.removed(), cx))
                    .child(kind_badge(kind, cx))
                    // What to do with the file is in its right-click menu,
                    // so the counts keep the row's right edge at any width.
                    .context_menu({
                        let panel = cx.weak_entity();
                        let path = file.path.clone();
                        move |menu, _, _| {
                            file_menu(menu, panel.clone(), path.clone(), open_path.clone())
                        }
                    }),
            )
            .into_any_element()
    }

    /// Takes an agent's review of the changes, in place of its review
    /// before: each finding a note on its line, and all of them to read in
    /// full under *Findings*, which is shown.
    pub fn set_review(
        &mut self,
        notes: Vec<crate::notes::Note>,
        findings: Vec<crate::notes::ReviewFinding>,
        cx: &mut Context<Self>,
    ) {
        self.notes.retain(|note| !note.from_review);
        self.notes.extend(notes);
        self.reading = if findings.is_empty() {
            Reading::Changes
        } else {
            self.view = GitView::Changes;
            Reading::Findings
        };
        self.findings = findings;
        self.list.remeasure_items(0..1);
        cx.notify();
    }

    /// What the pane beside the list shows now: what was asked for, while
    /// there is such a thing to show.
    pub(crate) fn shown_reading(&self) -> Reading {
        match self.reading {
            Reading::Findings if self.findings.is_empty() => Reading::Changes,
            Reading::Explanation if self.explanation.is_none() => Reading::Changes,
            reading => reading,
        }
    }

    /// Drops finding `label` (it was looked at and is not to be fixed), and
    /// its note with it.
    pub(crate) fn dismiss_finding(&mut self, label: &str, cx: &mut Context<Self>) {
        self.findings.retain(|finding| finding.label != label);
        let prefix = format!("{label} ");
        self.notes
            .retain(|note| !(note.from_review && note.text.starts_with(&prefix)));
        self.list.remeasure_items(0..1);
        cx.notify();
    }

    /// Gives the findings (all, or the one named) to the chat in front to
    /// fix, each in full. They leave the pane with that, as notes do.
    pub(crate) fn fix_findings(&mut self, label: Option<&str>, cx: &mut Context<Self>) {
        let (asked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.findings)
            .into_iter()
            .partition(|finding| label.is_none_or(|label| finding.label == label));
        self.findings = kept;
        if asked.is_empty() {
            return;
        }
        for finding in &asked {
            let prefix = format!("{} ", finding.label);
            self.notes
                .retain(|note| !(note.from_review && note.text.starts_with(&prefix)));
        }
        self.list.remeasure_items(0..1);
        cx.emit(ChangesPanelEvent::SendNotes(crate::notes::findings_prompt(
            &asked, &self.root,
        )));
        cx.notify();
    }

    /// Adds a review note.
    pub fn add_note(&mut self, note: crate::notes::Note, cx: &mut Context<Self>) {
        if !note.text.trim().is_empty() {
            self.notes.push(note);
            self.list.remeasure_items(0..1);
            cx.notify();
        }
    }

    /// The changes list's rows: the top (commit box, header), each file's
    /// row, and the new files.
    fn rows(&self) -> (Vec<Row>, Vec<TreeRow>) {
        let State::Loaded(changes) = &self.state else {
            return (Vec::new(), Vec::new());
        };
        let mut rows = vec![Row::Top];
        let add_file = |rows: &mut Vec<Row>, ix: usize| rows.push(Row::File(ix));
        let tree = if as_tree() {
            let paths: Vec<&str> = changes
                .files
                .iter()
                .map(|file| file.path.as_str())
                .collect();
            let tree = change_tree::layout(&paths, &self.folded);
            for (at, row) in tree.iter().enumerate() {
                match row {
                    TreeRow::Folder { .. } => rows.push(Row::Folder(at)),
                    TreeRow::File { ix, .. } => add_file(&mut rows, *ix),
                }
            }
            tree
        } else {
            for ix in 0..changes.files.len() {
                add_file(&mut rows, ix);
            }
            Vec::new()
        };
        if !changes.untracked.is_empty() {
            rows.push(Row::Untracked);
        }
        (rows, tree)
    }

    /// Takes the rows as they are now; the list keeps its place.
    fn sync_rows(&mut self) {
        let (rows, tree) = self.rows();
        self.tree = tree;
        if rows != self.list_rows {
            // A reset scrolls to the top: going through the files one by
            // one, each kept or discarded file would throw the list back.
            let top = self.list.logical_scroll_top();
            self.list.reset(rows.len());
            if top.item_ix < rows.len() {
                self.list.scroll_to(top);
            } else if let Some(last) = rows.len().checked_sub(1) {
                self.list.scroll_to(gpui_kit::ListOffset {
                    item_ix: last,
                    offset_in_item: gpui_kit::px(0.),
                });
            }
            self.list_rows = rows;
        } else {
            // The same rows, but the top can be another height now.
            self.list.remeasure();
        }
    }

    fn render_list_item(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let (State::Loaded(changes), Some(row)) = (&self.state, self.list_rows.get(ix).copied())
        else {
            return div().into_any_element();
        };
        let changes = changes.clone();
        match row {
            Row::Top => v_flex()
                .w_full()
                .child(div().flex_none().child(self.commit_box.clone()))
                .children(self.render_conflicts(cx))
                .child(div().flex_none().child(self.render_header(cx)))
                .children(self.render_notes_bar(cx))
                .into_any_element(),
            Row::Folder(at) => div()
                .px_2()
                .child(self.render_folder(at, cx))
                .into_any_element(),
            Row::File(file) => div()
                .px_2()
                .child(self.render_file(file, &changes.files[file], cx))
                .into_any_element(),
            Row::Untracked => div()
                .px_2()
                .pb_3()
                .child(self.render_untracked(&changes.untracked, cx))
                .into_any_element(),
        }
    }

    /// The bar over the changes while there are notes: how many, and
    /// sending them to the chat.
    fn render_notes_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.notes.is_empty() {
            return None;
        }
        let count = self.notes.len();
        Some(
            h_flex()
                .flex_none()
                .mx_2()
                .mb_1()
                .px_2()
                .py_1()
                .gap_2()
                .rounded(cx.theme().radius)
                .bg(cx.theme().muted)
                .text_xs()
                .child(div().flex_1().child(format!(
                    "{count} review note{}",
                    if count == 1 { "" } else { "s" }
                )))
                .child(
                    Button::new("clear-notes")
                        .ghost()
                        .xsmall()
                        .label("Clear")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.notes.clear();
                            this.findings.clear();
                            this.list.remeasure();
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("send-notes")
                        .small()
                        .primary()
                        .label(if self.notes.iter().any(|note| note.from_review) {
                            "Fix with agent"
                        } else {
                            "Send to chat"
                        })
                        .tooltip("Give every note to the chat in front, as one message")
                        .on_click(cx.listener(|this, _, _, cx| {
                            // A review's findings go in full; notes written
                            // by hand as they were written.
                            let own: Vec<_> = std::mem::take(&mut this.notes)
                                .into_iter()
                                .filter(|note| !note.from_review)
                                .collect();
                            let findings = std::mem::take(&mut this.findings);
                            let mut text = String::new();
                            if !findings.is_empty() {
                                text.push_str(&crate::notes::findings_prompt(
                                    &findings, &this.root,
                                ));
                            }
                            if !own.is_empty() {
                                if !text.is_empty() {
                                    text.push('\n');
                                }
                                text.push_str(&crate::notes::prompt(&own, &this.root));
                            }
                            this.list.remeasure();
                            cx.emit(ChangesPanelEvent::SendNotes(text));
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_untracked(&self, all: &[String], cx: &mut Context<Self>) -> AnyElement {
        // A folder missing from .gitignore (`node_modules`) can hold tens of
        // thousands: the first ones show, and how many more there are.
        const SHOWN: usize = 500;
        let untracked = &all[..all.len().min(SHOWN)];
        let more = all.len() - untracked.len();
        let heading = div()
            .px_1p5()
            .pt_3()
            .pb_1()
            .text_xs()
            .font_weight(gpui_kit::FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child("New files");
        let rows: Vec<AnyElement> = if as_tree() {
            // Folded with a prefix, apart from the changed files' folders.
            let folded: HashSet<String> = self
                .folded
                .iter()
                .filter_map(|key| key.strip_prefix(NEW_FOLDER).map(str::to_string))
                .collect();
            let paths: Vec<&str> = untracked.iter().map(String::as_str).collect();
            change_tree::layout(&paths, &folded)
                .into_iter()
                .enumerate()
                .map(|(at, row)| match row {
                    TreeRow::Folder {
                        path,
                        label,
                        depth,
                        files,
                    } => self.folder_row(
                        ("new-folder", at),
                        format!("{NEW_FOLDER}{path}"),
                        path,
                        label,
                        depth,
                        files,
                        None,
                        cx,
                    ),
                    TreeRow::File { ix, depth } => {
                        self.untracked_row(&untracked[ix], Some(depth), cx)
                    }
                })
                .collect()
        } else {
            untracked
                .iter()
                .map(|path| self.untracked_row(path, None, cx))
                .collect()
        };
        v_flex()
            .child(heading)
            .children(rows)
            .when(more > 0, |this| {
                this.child(
                    div()
                        .px_1p5()
                        .pt_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "{more} more new files not shown (a folder to add to .gitignore?)."
                        )),
                )
            })
            .into_any_element()
    }

    /// A new file's row (indented at `depth` in View as Tree).
    fn untracked_row(
        &self,
        path: &str,
        depth: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = path.to_string();
        let viewed = self.is_viewed(path);
        let selected = self.review.selected.as_deref() == Some(path);
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (format!("{dir}/"), name.to_string()),
            None => (String::new(), path.to_string()),
        };
        h_flex()
            // By its path: a list position would name another file once
            // the list changes.
            .id(SharedString::from(format!("new-file-{path}")))
            .aria_label(path.to_string())
            .test_support()
            .h(ph_theme::dense(1.75, cx))
            .px_1p5()
            .when_some(depth, |this, depth| this.pl(tree_indent(depth)))
            .gap_1p5()
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .map(|this| {
                if selected {
                    this.bg(cx.theme().list_active)
                } else {
                    this.hover(|style| style.bg(cx.theme().list_hover))
                }
            })
            .text_sm()
            // Shown in the diff beside the list, all its lines added; its
            // menu opens the file itself.
            .on_click(cx.listener(move |this, _, _, cx| this.select_file(open.clone(), cx)))
            .child(viewed_tick(
                SharedString::from(format!("viewed-{path}")),
                path.to_string(),
                viewed,
                cx.weak_entity(),
            ))
            .child(
                div()
                    .w_3()
                    .flex_none()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().success)
                    .child("A"),
            )
            .child(ph_ui::file_icon_element(&name, ph_ui::rems_from_px(14.)))
            .child(div().flex_none().child(name))
            .when(depth.is_none(), |this| {
                this.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(dir),
                )
            })
            .context_menu({
                let (panel, path) = (cx.weak_entity(), path.to_string());
                move |menu, _, _| new_file_menu(menu, panel.clone(), path.clone())
            })
            .into_any_element()
    }

    /// Changed folder `at` of View as Tree.
    fn render_folder(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(TreeRow::Folder {
            path,
            label,
            depth,
            files,
        }) = self.tree.get(at).cloned()
        else {
            return div().into_any_element();
        };
        let counts = match &self.state {
            State::Loaded(changes) => files.iter().fold((0, 0), |(added, removed), ix| {
                let file = &changes.files[*ix];
                (added + file.added(), removed + file.removed())
            }),
            _ => (0, 0),
        };
        self.folder_row(
            ("change-folder", at),
            path.clone(),
            path,
            label,
            depth,
            files,
            Some(counts),
            cx,
        )
    }

    /// A folder row: folds on click; its menu keeps, discards or ignores
    /// what is in it. `key` is what it folds by; `counts` the lines its
    /// changed files add and remove (none for new files).
    #[allow(clippy::too_many_arguments)]
    fn folder_row(
        &self,
        id: (&'static str, usize),
        key: String,
        path: String,
        label: String,
        depth: usize,
        files: Vec<usize>,
        counts: Option<(usize, usize)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let folded = self.folded.contains(&key);
        let new_files = counts.is_none();
        // By path: the menu stays open while the list changes, and a
        // position would then name another file.
        let files: Vec<String> = if new_files {
            Vec::new()
        } else {
            files
                .iter()
                .filter_map(|ix| self.file(*ix).map(|file| file.path.clone()))
                .collect()
        };
        h_flex()
            .id(id)
            .h(ph_theme::dense(1.75, cx))
            .px_1p5()
            .pl(tree_indent(depth))
            .gap_1p5()
            .rounded(cx.theme().radius)
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().list_hover))
            .text_sm()
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.folded.remove(&key) {
                    this.folded.insert(key.clone());
                }
                this.sync_rows();
                cx.notify();
            }))
            .child(
                Icon::new(if folded {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .xsmall()
                .text_color(cx.theme().muted_foreground),
            )
            .child(ph_ui::folder_icon_element(&label, ph_ui::rems_from_px(14.)))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .when_some(counts, |this, (added, removed)| {
                // The width of a file's kind letter, so counts line up.
                this.child(change_counts(added, removed, cx))
                    .child(div().flex_none().w_4())
            })
            .context_menu({
                let panel = cx.weak_entity();
                move |menu, _, _| {
                    folder_menu(menu, panel.clone(), path.clone(), files.clone(), new_files)
                }
            })
            .into_any_element()
    }
}

/// Folds a new files' folder apart from a changed one of the same path.
const NEW_FOLDER: &str = "new:";

/// `+12 −3`, in the git colours, small.
fn change_counts(added: usize, removed: usize, cx: &gpui_kit::App) -> impl IntoElement {
    h_flex()
        .flex_none()
        .gap_1()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .when(added > 0, |this| {
            this.child(
                div()
                    .text_color(cx.theme().success)
                    .child(format!("+{added}")),
            )
        })
        .when(removed > 0, |this| {
            this.child(
                div()
                    .text_color(cx.theme().danger)
                    .child(format!("−{removed}")),
            )
        })
}

impl Render for ChangesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (width, probe) = ph_ui::measure::width_of("git-width", window, cx);
        let room = width.map(|width| ph_ui::measure::design_px(width, window));
        // With the room, the diff is beside the list; else under it.
        self.wide = room.map(|room| room >= REVIEW_BESIDE);
        // The summary, a named button and two icons need about this much
        // room; beside the diff the list has less than that.
        self.narrow = self.wide == Some(true) || room.is_some_and(|room| room < 400.);
        let body: AnyElement = match self.view {
            GitView::History => self
                .history
                .clone()
                .map(IntoElement::into_any_element)
                .unwrap_or_else(|| div().into_any_element()),
            GitView::Stashes => self
                .stashes
                .clone()
                .map(IntoElement::into_any_element)
                .unwrap_or_else(|| div().into_any_element()),
            GitView::Branch => self.render_branch(cx),
            GitView::Changes => match &self.conflict {
                Some(conflict) => conflict.clone().into_any_element(),
                None => self.render_changes(window, cx),
            },
        };
        v_flex()
            .relative()
            .size_full()
            .child(probe)
            .child(self.render_tabs(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}

impl ChangesPanel {
    fn render_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let is_repo = !matches!(self.state, State::NotRepository | State::Loading);
        let review: AnyElement = match &self.state {
            State::Loading => div().into_any_element(),
            State::NotRepository => EmptyState::new("Not a git repository")
                .icon(Icons::GitCompare)
                .description(
                    "Reviewing changes needs git. Run `git init` in the project folder to start.",
                )
                .into_any_element(),
            State::Failed(message) => EmptyState::new("Could not read changes")
                .icon(IconName::CircleAlert)
                .description(message.clone())
                .into_any_element(),
            State::Loaded(changes) if changes.files.is_empty() && changes.untracked.is_empty() => {
                EmptyState::new("No changes")
                    .icon(Icons::GitCompare)
                    .description(if changes.staged_files > 0 {
                        "Everything is kept (staged). Commit when ready."
                    } else {
                        "Edits made by you or an agent appear here for review."
                    })
                    .into_any_element()
            }
            State::Loaded(_) => {
                // Drawn only where it shows (see `list`).
                if self.list_rows.is_empty() {
                    self.sync_rows();
                }
                let entity = cx.entity().downgrade();
                use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
                let list = div()
                    .relative()
                    .size_full()
                    .child(
                        gpui_kit::list(self.list.clone(), move |ix, _, cx| {
                            entity
                                .update(cx, |this, cx| this.render_list_item(ix, cx))
                                .unwrap_or_else(|_| div().into_any_element())
                        })
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.list)
                    .into_any_element();
                // Only new files, none picked: there is no diff to show.
                // Which way to divide the pane is decided once its width is
                // known (a frame later): a split first made too narrow
                // would keep those shares when given the room.
                // The explanation shows there too, also of new files alone.
                let (Some(wide), true) = (
                    self.wide,
                    self.review.has_files(cx) || self.shown_reading() != Reading::Changes,
                ) else {
                    return list;
                };
                let diff = self.render_review(cx);
                return if wide {
                    h_resizable("git-review-split")
                        .with_state(&self.review.split)
                        .child(
                            resizable_panel()
                                .size(ph_ui::scaled_px(340., window))
                                .size_range(
                                    ph_ui::scaled_px(260., window)..ph_ui::scaled_px(520., window),
                                )
                                .child(list),
                        )
                        .child(resizable_panel().child(diff))
                        .into_any_element()
                } else {
                    v_resizable("git-review-stack")
                        .with_state(&self.review.stack)
                        .child(
                            resizable_panel()
                                .size(ph_ui::scaled_px(300., window))
                                .size_range(ph_ui::scaled_px(140., window)..gpui_kit::Pixels::MAX)
                                .child(list),
                        )
                        .child(resizable_panel().child(diff))
                        .into_any_element()
                };
            }
        };
        v_flex()
            .id("git-changes")
            .size_full()
            .overflow_y_scrollbar()
            .when(is_repo, |this| {
                this.child(div().flex_none().child(self.commit_box.clone()))
                    .children(self.render_conflicts(cx))
                    .child(div().flex_none().child(self.render_header(cx)))
                    .children(self.render_notes_bar(cx))
            })
            .child(div().flex_none().child(review))
            .into_any_element()
    }
}

/// The tick at the start of a changed file's row: its changes were looked
/// at. (The arrow that unfolded them in the list stood here.)
fn viewed_tick(
    id: SharedString,
    path: String,
    viewed: bool,
    panel: gpui_kit::WeakEntity<ChangesPanel>,
) -> impl IntoElement {
    div()
        .flex_none()
        // A press on the tick is not one on the row.
        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
            cx.stop_propagation()
        })
        .child(
            gpui_kit::component::checkbox::Checkbox::new(id)
                .checked(viewed)
                .tooltip(if viewed {
                    "Viewed. Changes made after this take the tick off."
                } else {
                    "Mark as viewed"
                })
                .on_click(move |checked: &bool, _, cx| {
                    cx.stop_propagation();
                    _ = panel.update(cx, |panel, cx| panel.set_viewed(&path, *checked, cx));
                }),
        )
}

/// Asks for a review note on `line` of `path` (a line of the file as it
/// was, when `removed`); OK adds it to the panel.
fn ask_note(
    path: String,
    line: u32,
    removed: bool,
    code: String,
    window: &mut Window,
    cx: &mut Context<ChangesPanel>,
) {
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::input::{Input, InputState};
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("What should change here?"));
    let panel = cx.entity().downgrade();
    let focus = input.clone();
    let title = format!("Note on {path}:{line}");
    window.open_dialog(cx, move |dialog, window, _| {
        let (input, panel, path, code) = (input.clone(), panel.clone(), path.clone(), code.clone());
        dialog
            .title(title.clone())
            .w(ph_ui::scaled_px(520., window))
            .child(Input::new(&input))
            .footer(ph_ui::dialog_buttons("Add note", true))
            .on_ok(move |_, _, cx| {
                let text = input.read(cx).value().to_string();
                let note = crate::notes::Note {
                    path: path.clone(),
                    line,
                    code: code.clone(),
                    text,
                    from_review: false,
                    removed,
                };
                _ = panel.update(cx, |panel, cx| panel.add_note(note, cx));
                true
            })
    });
    focus.update(cx, |input, cx| input.focus(window, cx));
}

/// The menu of changed file `path`: see its changes, open it, keep or
/// discard it.
fn file_menu(
    menu: gpui_kit::component::menu::PopupMenu,
    panel: gpui_kit::WeakEntity<ChangesPanel>,
    path: String,
    open_path: String,
) -> gpui_kit::component::menu::PopupMenu {
    use gpui_kit::component::menu::PopupMenuItem;
    let diff = {
        let (panel, path) = (panel.clone(), path.clone());
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
            _ = panel.update(cx, |panel, cx| panel.select_file(path.clone(), cx));
        }
    };
    let open = {
        let panel = panel.clone();
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
            _ = panel.update(cx, |_, cx| {
                cx.emit(ChangesPanelEvent::OpenFile {
                    path: open_path.clone(),
                    line: 0,
                })
            });
        }
    };
    let keep = {
        let (panel, path) = (panel.clone(), path.clone());
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut gpui_kit::App| {
            _ = panel.update(cx, |panel, cx| panel.keep_path(path.clone(), window, cx));
        }
    };
    let discard = {
        let (panel, path) = (panel.clone(), path.clone());
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut gpui_kit::App| {
            _ = panel.update(cx, |panel, cx| {
                panel.discard_files(std::slice::from_ref(&path), window, cx)
            });
        }
    };
    menu.item(
        PopupMenuItem::new("Show Changes")
            .icon(Icons::GitCompare)
            .on_click(diff),
    )
    .item(
        PopupMenuItem::new("Open File")
            .icon(IconName::File)
            .on_click(open),
    )
    .separator()
    .item(
        PopupMenuItem::new("Keep")
            .icon(IconName::Check)
            .on_click(keep),
    )
    .item(
        PopupMenuItem::new("Discard Changes")
            .icon(IconName::Undo2)
            .on_click(discard),
    )
    .separator()
    .item(ignore_item(panel, path, false, true))
}

/// Add to .gitignore for `path` (a folder when `folder`). Git keeps
/// tracking a file it tracks already, so that one gets a word about it.
fn ignore_item(
    panel: gpui_kit::WeakEntity<ChangesPanel>,
    path: String,
    folder: bool,
    tracked: bool,
) -> gpui_kit::component::menu::PopupMenuItem {
    gpui_kit::component::menu::PopupMenuItem::new("Add to .gitignore")
        .icon(Icons::EyeOff)
        .on_click(move |_, window, cx| {
            _ = panel.update(cx, |panel, cx| {
                panel.add_to_gitignore(path.clone(), folder, tracked, window, cx)
            });
        })
}

/// The menu of a folder in View as Tree: keep, discard or ignore all of it.
fn folder_menu(
    menu: gpui_kit::component::menu::PopupMenu,
    panel: gpui_kit::WeakEntity<ChangesPanel>,
    path: String,
    files: Vec<String>,
    new_files: bool,
) -> gpui_kit::component::menu::PopupMenu {
    use gpui_kit::component::menu::PopupMenuItem;
    let keep = {
        let (panel, files, path) = (panel.clone(), files.clone(), path.clone());
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut gpui_kit::App| {
            _ = panel.update(cx, |panel, cx| {
                if new_files {
                    panel.keep_path(path.clone(), window, cx);
                } else {
                    panel.keep_files(files.clone(), window, cx);
                }
            });
        }
    };
    let discard = {
        let (panel, files) = (panel.clone(), files.clone());
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut gpui_kit::App| {
            _ = panel.update(cx, |panel, cx| panel.discard_files(&files, window, cx));
        }
    };
    let menu = menu.item(
        PopupMenuItem::new("Keep All")
            .icon(IconName::Check)
            .on_click(keep),
    );
    let menu = if new_files {
        menu
    } else {
        menu.item(
            PopupMenuItem::new("Discard All Changes")
                .icon(IconName::Undo2)
                .on_click(discard),
        )
    };
    menu.separator()
        .item(ignore_item(panel, path, true, !new_files))
}

/// How far a View as Tree row at `depth` is indented.
fn tree_indent(depth: usize) -> gpui_kit::Rems {
    ph_ui::rems_from_px(6. + 14. * depth as f32)
}

/// Whether the Git tab shows changes as a tree of folders (View as Tree),
/// the same in every Git tab of the session.
static AS_TREE: AtomicBool = AtomicBool::new(false);

fn as_tree() -> bool {
    AS_TREE.load(Ordering::Relaxed)
}

/// The menu of a new file: open it, or keep it for the commit.
fn new_file_menu(
    menu: gpui_kit::component::menu::PopupMenu,
    panel: gpui_kit::WeakEntity<ChangesPanel>,
    path: String,
) -> gpui_kit::component::menu::PopupMenu {
    use gpui_kit::component::menu::PopupMenuItem;
    let open = {
        let (panel, path) = (panel.clone(), path.clone());
        move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut gpui_kit::App| {
            _ = panel.update(cx, |_, cx| {
                cx.emit(ChangesPanelEvent::OpenFile {
                    path: path.clone(),
                    line: 0,
                })
            });
        }
    };
    let keep = {
        let (panel, path) = (panel.clone(), path.clone());
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut gpui_kit::App| {
            _ = panel.update(cx, |panel, cx| panel.keep_path(path.clone(), window, cx));
        }
    };
    menu.item(
        PopupMenuItem::new("Open File")
            .icon(IconName::File)
            .on_click(open),
    )
    .separator()
    .item(
        PopupMenuItem::new("Keep")
            .icon(IconName::Check)
            .on_click(keep),
    )
    .separator()
    .item(ignore_item(panel, path, false, false))
}

/// A letter for what happened to a file: A(dded), D(eleted), R(enamed),
/// M(odified), coloured as Git tools do.
fn kind_badge(kind: git::ChangeKind, cx: &gpui_kit::App) -> impl IntoElement {
    let (letter, color) = match kind {
        git::ChangeKind::New => ("A", cx.theme().success),
        git::ChangeKind::Deleted => ("D", cx.theme().danger),
        git::ChangeKind::Renamed => ("R", cx.theme().info),
        git::ChangeKind::Changed => ("M", cx.theme().warning),
    };
    div()
        .flex_none()
        .w_4()
        .text_xs()
        .font_weight(gpui_kit::FontWeight::BOLD)
        .text_color(color)
        .text_center()
        .child(letter)
}

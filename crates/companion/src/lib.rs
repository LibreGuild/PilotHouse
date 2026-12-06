//! The companion: a small pixel-art character in a corner of the screen,
//! over every app, for as long as the app runs.
//!
//! - **At rest** it is grey and still: nothing is going on.
//! - **While agents work** (a chat's turn, an agent's CLI, a review) it is
//!   in colour and moves.
//! - **When one needs the user** (a permission, a question) or **is done**,
//!   it says so: a speech bubble over its head for each, one on top of
//!   the other, naming the chat and what it asks or how it ended. A click
//!   on a bubble, or on the character, brings the app forward on that
//!   chat.
//!
//! So whoever went to another window sees, in the corner of the eye, that
//! work goes on, and is told when it is their turn, without a notification
//! to dig out of the system's list. (Those are still sent; this is beside
//! them.)
//!
//! It is a window of its own: borderless, see-through, above the others,
//! never taking the keyboard, and no larger than what it draws, so it is
//! in the way of nothing but itself. Which character, how large, on which
//! screen and in which corner, or not at all: [`Settings`], kept in the
//! store, and changed in Settings or from the menu a right click on it
//! opens.
//!
//! What is going on is not found out here: the window shell, which watches
//! every chat and agent once a second, says so ([`report`]), and opens what
//! a click asks for ([`Host`]).

mod sprites;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, AnyWindowHandle, App, AppContext as _, Bounds,
    Context, DisplayId, Entity, Global, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, canvas, div, fill, point, px, size,
};
use ph_store::Store;
use serde::{Deserialize, Serialize};

use sprites::{SIDE, Sprite};

/// The store's key for [`Settings`].
const KEY: &str = "companion";
/// How long news of something finished stays said.
const NEWS_FOR: Duration = Duration::from_secs(14);
/// A step of the character's movement.
const STEP: Duration = Duration::from_millis(280);
/// How long its menu stays open with the pointer away from it, and at most.
const MENU_AWAY: Duration = Duration::from_millis(900);
const MENU_AT_MOST: Duration = Duration::from_secs(30);
/// Between the character and the edges of the screen, and between the
/// things it draws (pixels; those of a bubble or the menu at the default
/// interface size).
const MARGIN: f32 = 14.;
const GAP: f32 = 6.;
/// A speech bubble's box, and the tail under the lowest one.
const BUBBLE: (f32, f32) = (272., 78.);
const TAIL: f32 = 8.;
/// The line that says how many more there are.
const MORE: f32 = 20.;
/// How many bubbles are stacked at most.
const BUBBLES: usize = 3;
/// The menu's width, a row of it, and the room around its rows.
const MENU: (f32, f32, f32) = (216., 28., 6.);
/// How far it hops, in the picture's squares: room kept over its head.
const HOP: f32 = 2.;

/// Which character it is.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Character {
    #[default]
    Dog,
    Duck,
    Cat,
    Ninja,
    Knight,
    Robot,
}

impl Character {
    pub const ALL: [Character; 6] = [
        Character::Dog,
        Character::Duck,
        Character::Cat,
        Character::Ninja,
        Character::Knight,
        Character::Robot,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Character::Dog => "Dog",
            Character::Duck => "Duck",
            Character::Cat => "Cat",
            Character::Ninja => "Ninja",
            Character::Knight => "Knight",
            Character::Robot => "Robot",
        }
    }

    fn sprite(self) -> &'static Sprite {
        match self {
            Character::Dog => &sprites::DOG,
            Character::Duck => &sprites::DUCK,
            Character::Cat => &sprites::CAT,
            Character::Ninja => &sprites::NINJA,
            Character::Knight => &sprites::KNIGHT,
            Character::Robot => &sprites::ROBOT,
        }
    }
}

/// How large it is drawn.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scale {
    Small,
    #[default]
    Medium,
    Large,
}

impl Scale {
    pub const ALL: [Scale; 3] = [Scale::Small, Scale::Medium, Scale::Large];

    pub fn label(self) -> &'static str {
        match self {
            Scale::Small => "Small",
            Scale::Medium => "Medium",
            Scale::Large => "Large",
        }
    }

    /// The side of one of the picture's squares, in pixels: whole ones, or
    /// the squares would blur into each other.
    fn square(self) -> f32 {
        match self {
            Scale::Small => 3.,
            Scale::Medium => 4.,
            Scale::Large => 6.,
        }
    }
}

/// Which corner of the screen it stands in.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Corner {
    #[default]
    BottomRight,
    BottomLeft,
}

impl Corner {
    pub const ALL: [Corner; 2] = [Corner::BottomRight, Corner::BottomLeft];

    pub fn label(self) -> &'static str {
        match self {
            Corner::BottomRight => "Bottom right",
            Corner::BottomLeft => "Bottom left",
        }
    }
}

/// The user's choices. Fields a build does not know are kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Shown at all.
    pub on: bool,
    pub character: Character,
    pub size: Scale,
    pub corner: Corner,
    /// In colour also at rest (it is grey then unless this says so).
    pub colour_at_rest: bool,
    /// The screen it stands on, by the system's lasting name for it
    /// (empty: the main one, as is a screen that is not there now).
    pub screen: String,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            on: true,
            character: Character::default(),
            size: Scale::default(),
            corner: Corner::default(),
            colour_at_rest: false,
            screen: String::new(),
            other: Default::default(),
        }
    }
}

/// A screen it can stand on.
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    /// What [`Settings::screen`] names it by (empty for the main one).
    pub key: String,
    /// "Screen 2 · 2560 × 1440".
    pub label: String,
}

/// The screens there are now, the main one first.
pub fn screens(cx: &App) -> Vec<Screen> {
    let main = cx.primary_display().map(|display| display.id());
    let mut displays = cx.displays();
    displays.sort_by_key(|display| Some(display.id()) != main);
    displays
        .iter()
        .enumerate()
        .map(|(ix, display)| {
            let is_main = Some(display.id()) == main;
            let bounds = display.bounds();
            Screen {
                key: if is_main {
                    String::new()
                } else {
                    display
                        .uuid()
                        .map(|uuid| uuid.to_string())
                        .unwrap_or_default()
                },
                label: format!(
                    "Screen {}{} · {} × {}",
                    ix + 1,
                    if is_main { " (main)" } else { "" },
                    f32::from(bounds.size.width).round(),
                    f32::from(bounds.size.height).round()
                ),
            }
        })
        .collect()
}

/// A chat (or an agent in a terminal) there is something to say about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// What the window shell knows it by, to open it.
    pub tag: String,
    /// Its name.
    pub title: String,
    /// What it asks, or said last.
    pub line: String,
}

/// How something ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Finished,
    Failed,
}

/// What goes on across the app, as of now.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// How many chats and agents are at work.
    pub working: usize,
    /// Those waiting for the user, the newest last.
    pub waiting: Vec<Note>,
    /// Those that ended since the last report.
    pub ended: Vec<(Note, Ending)>,
}

/// What the window shell lends.
#[derive(Clone, Copy)]
pub struct Host {
    /// Brings the app forward, on the chat with this tag (none: as it is).
    pub open: fn(Option<&str>, &mut App),
    /// Makes a window of the app's look, with no frame or shadow of the
    /// system's, and keeps it above the others.
    pub prepare: fn(&mut Window, &mut App),
}

struct Hub(Entity<Companion>);

impl Global for Hub {}

/// Starts the companion, in a build that has it. It shows with the first
/// [`report`].
pub fn init(store: Store, host: Host, cx: &mut App) {
    if !ph_brand::enabled(ph_brand::Feature::Companion) || cx.has_global::<Hub>() {
        return;
    }
    let settings = store.setting::<Settings>(KEY);
    let companion = cx.new(|cx| Companion {
        store,
        host,
        settings,
        working: 0,
        waiting: Vec::new(),
        news: Vec::new(),
        dismissed: HashSet::new(),
        trying: None,
        menu: None,
        step: 0,
        window: None,
        opening: None,
        _steps: None,
        _menu: None,
        // Where the last window closing ends the app, this one is not a
        // window to keep it running for.
        _closed: cx.on_window_closed(|cx, _| {
            if cfg!(target_os = "macos") {
                return;
            }
            let Some(hub) = cx.try_global::<Hub>() else {
                return;
            };
            let companion = hub.0.clone();
            let own = companion.read(cx).window.map(|(window, _)| window);
            if cx.windows().iter().all(|window| Some(*window) == own) {
                companion.update(cx, |companion, cx| companion.close(cx));
            }
        }),
    });
    cx.set_global(Hub(companion));
}

/// The choices as they are (the defaults in a build without it).
pub fn settings(cx: &App) -> Settings {
    cx.try_global::<Hub>()
        .map(|hub| hub.0.read(cx).settings.clone())
        .unwrap_or_default()
}

/// Changes the choices, keeps them, and shows it as they now say.
pub fn update_settings(cx: &mut App, change: impl FnOnce(&mut Settings)) {
    let Some(companion) = cx.try_global::<Hub>().map(|hub| hub.0.clone()) else {
        return;
    };
    companion.update(cx, |companion, cx| companion.change(change, cx));
}

/// Says what goes on now (once a second, from whoever watches the chats).
pub fn report(report: Report, cx: &mut App) {
    let Some(companion) = cx.try_global::<Hub>().map(|hub| hub.0.clone()) else {
        return;
    };
    companion.update(cx, |companion, cx| companion.take(report, cx));
}

/// Shows what it does, for a quarter of a minute: at work, then someone
/// waiting and something finished, as if agents were at it. For whoever
/// chooses a character, and wants to see it before an agent next runs.
pub fn try_it(cx: &mut App) {
    let Some(companion) = cx.try_global::<Hub>().map(|hub| hub.0.clone()) else {
        return;
    };
    companion.update(cx, |companion, cx| {
        companion.trying = Some(Instant::now());
        companion.dismissed.retain(|tag| !tag.starts_with(TRIED));
        companion.show(cx);
        cx.notify();
    });
}

/// The tags of what [`try_it`] says: nothing to open.
const TRIED: &str = "try-";
/// How [`try_it`] goes: at work alone, then with what it has to say.
const TRY_WORK: Duration = Duration::from_secs(3);
const TRY_FOR: Duration = Duration::from_secs(16);

/// What it is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mood {
    Rest,
    Work,
    /// Someone waits for the user.
    Call,
}

/// A page of its menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Main,
    Character,
    Size,
    Colour,
    Corner,
    Screen,
}

/// What its window was opened for: opened anew when this changes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
    scale: Scale,
    corner: Corner,
    /// The screen it is on (none: the main one).
    screen: Option<DisplayId>,
    /// How many bubbles are stacked, and whether a line says there are
    /// more.
    bubbles: usize,
    more: bool,
    /// The rows of its menu, while it is open.
    menu: Option<usize>,
    /// The interface size it was laid out for.
    rem: f32,
}

impl Layout {
    fn factor(&self) -> f32 {
        self.rem / 16.
    }

    /// The character's box: its picture, and room over its head to hop in.
    fn character(&self) -> (f32, f32) {
        let square = self.scale.square();
        (SIDE as f32 * square, (SIDE as f32 + HOP) * square)
    }

    /// What stands over the character (the menu, else the bubbles): its
    /// width and height, none when there is nothing.
    fn over(&self) -> Option<(f32, f32)> {
        let factor = self.factor();
        if let Some(rows) = self.menu {
            return Some((
                MENU.0 * factor,
                (rows as f32 * MENU.1 + 2. * MENU.2) * factor,
            ));
        }
        (self.bubbles > 0).then(|| {
            let stacked = self.bubbles as f32;
            (
                BUBBLE.0 * factor,
                (stacked * BUBBLE.1 + (stacked - 1.) * GAP + TAIL) * factor
                    + if self.more { (MORE + GAP) * factor } else { 0. },
            )
        })
    }

    /// The window's size.
    fn size(&self) -> (f32, f32) {
        let (width, height) = self.character();
        match self.over() {
            Some((over_width, over_height)) => (width.max(over_width), height + over_height),
            None => (width, height),
        }
    }
}

pub struct Companion {
    store: Store,
    host: Host,
    settings: Settings,
    working: usize,
    waiting: Vec<Note>,
    /// What ended, and until when it is said.
    news: Vec<(Note, Ending, Instant)>,
    /// Waiting chats whose bubble was closed: not said again while they
    /// go on waiting.
    dismissed: HashSet<String>,
    /// Since when it shows what it does ([`try_it`]).
    trying: Option<Instant>,
    /// Its menu, while it is open: the page, and since when.
    menu: Option<(Page, Instant)>,
    /// Counts the steps of its movement.
    step: usize,
    window: Option<(AnyWindowHandle, Layout)>,
    /// The window about to open (see [`Self::show`]).
    opening: Option<Layout>,
    _steps: Option<Task<()>>,
    /// Closes the menu once the pointer has been away from it a while.
    _menu: Option<Task<()>>,
    _closed: Subscription,
}

/// What a bubble says.
#[derive(Clone)]
struct Said {
    tag: String,
    title: SharedString,
    line: SharedString,
    kind: SaidKind,
}

#[derive(Clone, Copy, PartialEq)]
enum SaidKind {
    Waits,
    Ended(Ending),
}

impl Companion {
    fn take(&mut self, report: Report, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.news.retain(|(_, _, until)| *until > now);
        for (note, ending) in report.ended {
            self.news.retain(|(old, ..)| old.tag != note.tag);
            self.news.push((note, ending, now + NEWS_FOR));
        }
        // What waits no more may be said again when it next does.
        self.dismissed.retain(|tag| {
            tag.starts_with(TRIED) || report.waiting.iter().any(|note| &note.tag == tag)
        });
        // Something that waits again is not also news of having ended.
        self.news
            .retain(|(note, ..)| !report.waiting.iter().any(|waits| waits.tag == note.tag));
        let changed = self.working != report.working || self.waiting != report.waiting;
        self.working = report.working;
        self.waiting = report.waiting;
        self.show(cx);
        if changed {
            cx.notify();
        }
    }

    fn change(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        change(&mut self.settings);
        if let Err(err) = self.store.set_setting(KEY, &self.settings) {
            tracing::warn!("keeping the companion's settings: {err:#}");
        }
        self.show(cx);
        // Drawn anew also when its window stays as it is (another
        // character is the same size).
        cx.notify();
    }

    /// How far [`try_it`] has come, while it goes on.
    fn tried(&self) -> Option<Duration> {
        self.trying
            .map(|since| since.elapsed())
            .filter(|gone| *gone < TRY_FOR)
    }

    fn mood(&self) -> Mood {
        if let Some(gone) = self.tried() {
            return if gone < TRY_WORK {
                Mood::Work
            } else {
                Mood::Call
            };
        }
        if !self.waiting.is_empty() {
            Mood::Call
        } else if self.working > 0 {
            Mood::Work
        } else {
            Mood::Rest
        }
    }

    /// Whether anything goes on that it moves or speaks for.
    fn busy(&self) -> bool {
        self.mood() != Mood::Rest || !self.news.is_empty() || self.menu.is_some()
    }

    /// Everything it has to say, the newest last: who waits, then what
    /// ended.
    fn said(&self) -> Vec<Said> {
        let waits = |note: &Note| Said {
            tag: note.tag.clone(),
            title: note.title.clone().into(),
            line: if note.line.trim().is_empty() {
                "Waits for your answer".into()
            } else {
                note.line.clone().into()
            },
            kind: SaidKind::Waits,
        };
        let ended = |note: &Note, ending: Ending| Said {
            tag: note.tag.clone(),
            title: note.title.clone().into(),
            line: match (ending, note.line.trim()) {
                (Ending::Finished, "") => "Finished".into(),
                (Ending::Failed, "") => "Stopped with an error".into(),
                (Ending::Finished, line) => format!("Finished: {line}").into(),
                (Ending::Failed, line) => format!("Stopped: {line}").into(),
            },
            kind: SaidKind::Ended(ending),
        };
        let mut said: Vec<Said> = self
            .news
            .iter()
            .map(|(note, ending, _)| ended(note, *ending))
            .chain(self.waiting.iter().map(waits))
            .collect();
        if self.tried().is_some_and(|gone| gone >= TRY_WORK) {
            said.push(ended(
                &Note {
                    tag: format!("{TRIED}done"),
                    title: "Write the release notes".into(),
                    line: "The notes are in CHANGELOG.md".into(),
                },
                Ending::Finished,
            ));
            said.push(waits(&Note {
                tag: format!("{TRIED}waits"),
                title: "Fix the login bug".into(),
                line: "Allow: cargo test --workspace".into(),
            }));
        }
        said.retain(|said| !self.dismissed.contains(&said.tag));
        said
    }

    /// The screen the settings name, while it is there.
    fn screen(&self, cx: &App) -> Option<DisplayId> {
        if self.settings.screen.is_empty() {
            return None;
        }
        cx.displays()
            .iter()
            .find(|display| {
                display
                    .uuid()
                    .is_ok_and(|uuid| uuid.to_string() == self.settings.screen)
            })
            .map(|display| display.id())
    }

    /// The rows of the menu's page `page`.
    fn menu_rows(page: Page, cx: &App) -> usize {
        match page {
            // Character, size, colour, corner; the screen where there is
            // more than one; showing what it does, and hiding it.
            Page::Main => 4 + usize::from(cx.displays().len() > 1) + 2,
            Page::Character => 1 + Character::ALL.len(),
            Page::Size => 1 + Scale::ALL.len(),
            Page::Colour => 1 + 2,
            Page::Corner => 1 + Corner::ALL.len(),
            Page::Screen => 1 + cx.displays().len(),
        }
    }

    /// Shows it as it is to be now: its window open where the settings
    /// say, large enough for what it draws and no larger, or closed.
    fn show(&mut self, cx: &mut Context<Self>) {
        if !self.settings.on {
            self.menu = None;
            return self.close(cx);
        }
        // With no other window where the last one closing ends the app,
        // the app is ending: it does not hold it open.
        let others = cx
            .windows()
            .iter()
            .any(|window| Some(*window) != self.window.map(|(window, _)| window));
        if !others && !cfg!(target_os = "macos") {
            return self.close(cx);
        }
        let said = self.said().len();
        let layout = Layout {
            scale: self.settings.size,
            corner: self.settings.corner,
            screen: self.screen(cx),
            bubbles: said.min(BUBBLES),
            more: said > BUBBLES,
            menu: self.menu.map(|(page, _)| Self::menu_rows(page, cx)),
            rem: f32::from(cx.theme().font_size),
        };
        if self.window.is_some_and(|(_, shown)| shown == layout) || self.opening == Some(layout) {
            self.keep_stepping(cx);
            return;
        }
        let Some(bounds) = Self::bounds(layout, cx) else {
            return self.close(cx);
        };
        // Opened once this update is over: a window draws its view as it
        // opens, and the view is this. The one before goes when the new
        // one is there, so it is not gone for a moment in between.
        let (view, prepare) = (cx.entity(), self.host.prepare);
        self.opening = Some(layout);
        cx.defer(move |cx| {
            // Asked for otherwise meanwhile: that one opens, not this.
            if view.read(cx).opening != Some(layout) {
                return;
            }
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                // Never the window the keyboard is in, nor one to move or
                // size.
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                display_id: layout.screen,
                window_background: WindowBackgroundAppearance::Transparent,
                window_min_size: None,
                ..Default::default()
            };
            let root = view.clone();
            let opened = cx.open_window(options, move |window, cx| {
                prepare(window, cx);
                root
            });
            view.update(cx, |this, cx| {
                this.opening = None;
                match opened {
                    Ok(window) => {
                        let before = this.window.replace((window.into(), layout));
                        if let Some((before, _)) = before {
                            cx.defer(move |cx| {
                                _ = before.update(cx, |_, window, _| window.remove_window());
                            });
                        }
                    }
                    Err(err) => tracing::warn!("the companion could not be shown: {err:#}"),
                }
                this.keep_stepping(cx);
                cx.notify();
            });
        });
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.opening = None;
        if let Some((window, _)) = self.window.take() {
            // After this update: the window may be the one asking.
            cx.defer(move |cx| {
                _ = window.update(cx, |_, window, _| window.remove_window());
            });
        }
        self._steps = None;
    }

    /// The window's box on the screen for `layout`.
    fn bounds(layout: Layout, cx: &App) -> Option<Bounds<Pixels>> {
        let display = match layout.screen {
            Some(id) => cx
                .displays()
                .into_iter()
                .find(|display| display.id() == id)?,
            None => cx.primary_display()?,
        };
        let screen = display.visible_bounds();
        let (width, height) = layout.size();
        let left = match layout.corner {
            Corner::BottomRight => screen.right() - px(MARGIN + width),
            Corner::BottomLeft => screen.left() + px(MARGIN),
        };
        let top = screen.bottom() - px(MARGIN + height);
        Some(Bounds::new(point(left, top), size(px(width), px(height))))
    }

    /// Moves while there is something to move for, and takes down what
    /// was said when its time is over; at rest nothing ticks.
    fn keep_stepping(&mut self, cx: &mut Context<Self>) {
        if !self.busy() || (self.window.is_none() && self.opening.is_none()) {
            self._steps = None;
            return;
        }
        if self._steps.is_some() {
            return;
        }
        self._steps = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(STEP).await;
                let going = this.update(cx, |this, cx| {
                    this.step = this.step.wrapping_add(1);
                    let now = Instant::now();
                    this.news.retain(|(_, _, until)| *until > now);
                    if this.trying.is_some() && this.tried().is_none() {
                        this.trying = None;
                    }
                    if this
                        .menu
                        .is_some_and(|(_, since)| since.elapsed() > MENU_AT_MOST)
                    {
                        this.menu = None;
                    }
                    // What it says may have changed with the time alone.
                    this.show(cx);
                    cx.notify();
                    this.busy()
                });
                if !matches!(going, Ok(true)) {
                    break;
                }
            }
            _ = this.update(cx, |this, cx| {
                this._steps = None;
                this.step = 0;
                cx.notify();
            });
        }));
    }

    /// A click on it, or on what it says: the app comes forward there.
    fn answer(&mut self, tag: Option<String>, cx: &mut Context<Self>) {
        // What was said was heard.
        if let Some(tag) = &tag {
            self.news.retain(|(note, ..)| &note.tag != tag);
            self.dismissed.insert(tag.clone());
        }
        let open = self.host.open;
        // What it only showed how it would say has nothing to open.
        let tag = tag.filter(|tag| !tag.starts_with(TRIED));
        // After this update: opening a chat may ask about this window.
        cx.defer(move |cx| open(tag.as_deref(), cx));
        self.show(cx);
        cx.notify();
    }

    /// A bubble was closed: what it said is not said again.
    fn dismiss(&mut self, said: &Said, cx: &mut Context<Self>) {
        match said.kind {
            SaidKind::Waits => {
                self.dismissed.insert(said.tag.clone());
            }
            SaidKind::Ended(_) => {
                self.news.retain(|(note, ..)| note.tag != said.tag);
                self.dismissed.insert(said.tag.clone());
            }
        }
        self.show(cx);
        cx.notify();
    }

    /// Opens its menu at `page`, or closes it.
    fn set_menu(&mut self, page: Option<Page>, cx: &mut Context<Self>) {
        self.menu = page.map(|page| (page, Instant::now()));
        self._menu = None;
        self.show(cx);
        cx.notify();
    }

    /// The pointer came over its window, or left it: a menu left alone
    /// closes after a moment.
    fn hovered(&mut self, over: bool, cx: &mut Context<Self>) {
        if over || self.menu.is_none() {
            self._menu = None;
            return;
        }
        self._menu = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MENU_AWAY).await;
            _ = this.update(cx, |this, cx| this.set_menu(None, cx));
        }));
    }

    /// The character: its squares, painted. In colour while something goes
    /// on, hopping on every other step (faster, and higher, while someone
    /// waits); grey and still at rest, unless it was asked to keep its
    /// colours.
    fn render_character(&self, layout: Layout, cx: &mut Context<Self>) -> impl IntoElement {
        let sprite = self.settings.character.sprite();
        let square = layout.scale.square();
        let mood = self.mood();
        let grey = mood == Mood::Rest && !self.settings.colour_at_rest;
        let (pose, hop) = match mood {
            Mood::Rest => (0, 0.),
            Mood::Work => (self.step / 2 % 2, if self.step % 4 == 1 { 1. } else { 0. }),
            Mood::Call => (self.step % 2, if self.step % 2 == 1 { HOP } else { 0. }),
        };
        let (width, height) = layout.character();
        let tag = self.said().last().map(|said| said.tag.clone());
        div()
            .id("companion")
            .flex_none()
            .w(px(width))
            .h(px(height))
            .cursor_pointer()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        // Its feet on the box's floor; the room over its
                        // head is what it hops into.
                        let floor = (HOP - hop) * square;
                        for y in 0..SIDE {
                            for x in 0..SIDE {
                                let Some(color) = sprite.square(pose, x, y) else {
                                    continue;
                                };
                                let color = if grey {
                                    sprites::at_rest(color)
                                } else {
                                    color.into()
                                };
                                let origin = bounds.origin
                                    + point(px(x as f32 * square), px(y as f32 * square + floor));
                                window.paint_quad(fill(
                                    Bounds::new(origin, size(px(square), px(square))),
                                    color,
                                ));
                            }
                        }
                    },
                )
                .size_full(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                // With its menu open, a click on it puts the menu away.
                if this.menu.is_some() {
                    this.set_menu(None, cx);
                } else {
                    this.answer(tag.clone(), cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    let page = this.menu.is_none().then_some(Page::Main);
                    this.set_menu(page, cx);
                }),
            )
    }

    /// One thing it says: a bubble, the lowest with a tail that points at
    /// the character. It comes up out of the character as it appears.
    fn render_bubble(
        &self,
        said: Said,
        lowest: bool,
        layout: Layout,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let mark = match said.kind {
            SaidKind::Waits => theme.warning,
            SaidKind::Ended(Ending::Finished) => theme.success,
            SaidKind::Ended(Ending::Failed) => theme.danger,
        };
        let (fill_color, edge) = (theme.popover, theme.border);
        let tag = said.tag.clone();
        let id = SharedString::from(format!("companion-bubble-{}", said.tag));
        let closed = said.clone();
        let bubble = h_flex()
            .id(id.clone())
            .flex_none()
            .w(ph_ui::rems_from_px(BUBBLE.0))
            .h(ph_ui::rems_from_px(BUBBLE.1))
            .items_start()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(edge)
            .bg(fill_color)
            .text_color(theme.popover_foreground)
            .cursor_pointer()
            .child(div().flex_none().mt_1p5().size_2().rounded_full().bg(mark))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(said.title.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .line_clamp(2)
                            .child(said.line.clone()),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{id}-close")))
                    .flex_none()
                    .p_0p5()
                    .rounded(theme.radius)
                    .text_color(theme.muted_foreground)
                    .hover(|style| style.bg(theme.list_hover))
                    .child(Icon::new(IconName::Close).xsmall())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.dismiss(&closed, cx);
                    })),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.answer(Some(tag.clone()), cx)));
        // The tail: a small triangle under the bubble, over the middle of
        // the character.
        let tail = lowest.then(|| {
            let factor = layout.factor();
            let (tail, half) = (TAIL * factor, TAIL * factor * 0.75);
            let middle = layout.character().0 / 2.;
            let left = layout.corner == Corner::BottomLeft;
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let x = if left {
                        bounds.left() + px(middle)
                    } else {
                        bounds.right() - px(middle)
                    };
                    // A pixel into the bubble, so no line shows between.
                    let top = bounds.top() - px(1.);
                    let mut path = gpui_kit::Path::new(point(x - px(half), top));
                    path.line_to(point(x + px(half), top));
                    path.line_to(point(x, top + px(tail)));
                    window.paint_path(path, fill_color);
                },
            )
            .w_full()
            .h(px(TAIL * layout.factor()))
        });
        v_flex()
            .flex_none()
            .child(bubble)
            .children(tail)
            .with_animation(
                id,
                Animation::new(Duration::from_millis(260)).with_easing(gpui_kit::ease_out_quint()),
                |this, delta| this.opacity(delta).mt(px((1. - delta) * 10.)),
            )
            .into_any_element()
    }

    /// Its menu: what a right click on it opens. A page of rows; a row of
    /// the first page opens the page of its choices, and a choice is made
    /// with a click.
    fn render_menu(&self, page: Page, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let settings = self.settings.clone();
        let row = |id: String| {
            h_flex()
                .id(SharedString::from(id))
                .flex_none()
                .h(ph_ui::rems_from_px(MENU.1))
                .px_2()
                .gap_2()
                .rounded(theme.radius)
                .text_sm()
                .cursor_pointer()
                .hover(|style| style.bg(theme.list_hover))
        };
        // A row of the first page: what it is, what is chosen, and on.
        let opens = |label: &'static str, value: String, to: Page| {
            row(format!("companion-menu-{label}"))
                .child(div().flex_1().child(label))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(value),
                )
                .child(
                    Icon::new(IconName::ChevronRight)
                        .xsmall()
                        .text_color(theme.muted_foreground),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.set_menu(Some(to), cx)))
                .into_any_element()
        };
        // A page's first row: back to the first page.
        let back = |label: &'static str| {
            row(format!("companion-menu-back-{label}"))
                .text_color(theme.muted_foreground)
                .child(Icon::new(IconName::ChevronLeft).xsmall())
                .child(label)
                .on_click(cx.listener(|this, _, _, cx| this.set_menu(Some(Page::Main), cx)))
                .into_any_element()
        };
        // A choice: ticked when it is the one, and made with a click.
        let choice = |label: String, chosen: bool, set: Box<dyn Fn(&mut Settings)>| {
            row(format!("companion-choice-{label}"))
                .child(div().w_4().flex_none().when(chosen, |this| {
                    this.child(Icon::new(IconName::Check).xsmall())
                }))
                .child(div().flex_1().truncate().child(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change(|settings| set(settings), cx);
                    this.set_menu(None, cx);
                }))
                .into_any_element()
        };
        let screens = screens(cx);
        let rows: Vec<AnyElement> = match page {
            Page::Main => {
                let mut rows = vec![
                    opens(
                        "Character",
                        settings.character.label().into(),
                        Page::Character,
                    ),
                    opens("Size", settings.size.label().into(), Page::Size),
                    opens(
                        "Colour",
                        if settings.colour_at_rest {
                            "Always"
                        } else {
                            "Grey at rest"
                        }
                        .into(),
                        Page::Colour,
                    ),
                    opens("Corner", settings.corner.label().into(), Page::Corner),
                ];
                if screens.len() > 1 {
                    let on = screens
                        .iter()
                        .position(|screen| screen.key == settings.screen)
                        .unwrap_or(0);
                    rows.push(opens("Screen", format!("{}", on + 1), Page::Screen));
                }
                rows.push(
                    row("companion-menu-try".into())
                        .child("Show what it does")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.trying = Some(Instant::now());
                            this.dismissed.retain(|tag| !tag.starts_with(TRIED));
                            this.set_menu(None, cx);
                        }))
                        .into_any_element(),
                );
                rows.push(
                    row("companion-menu-hide".into())
                        .child("Hide the companion")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.menu = None;
                            this.change(|settings| settings.on = false, cx);
                        }))
                        .into_any_element(),
                );
                rows
            }
            Page::Character => std::iter::once(back("Character"))
                .chain(Character::ALL.into_iter().map(|character| {
                    choice(
                        character.label().into(),
                        settings.character == character,
                        Box::new(move |settings| settings.character = character),
                    )
                }))
                .collect(),
            Page::Size => std::iter::once(back("Size"))
                .chain(Scale::ALL.into_iter().map(|scale| {
                    choice(
                        scale.label().into(),
                        settings.size == scale,
                        Box::new(move |settings| settings.size = scale),
                    )
                }))
                .collect(),
            Page::Colour => std::iter::once(back("Colour"))
                .chain([false, true].into_iter().map(|always| {
                    choice(
                        if always {
                            "Always in colour"
                        } else {
                            "Grey at rest"
                        }
                        .into(),
                        settings.colour_at_rest == always,
                        Box::new(move |settings| settings.colour_at_rest = always),
                    )
                }))
                .collect(),
            Page::Corner => std::iter::once(back("Corner"))
                .chain(Corner::ALL.into_iter().map(|corner| {
                    choice(
                        corner.label().into(),
                        settings.corner == corner,
                        Box::new(move |settings| settings.corner = corner),
                    )
                }))
                .collect(),
            Page::Screen => std::iter::once(back("Screen"))
                .chain(screens.into_iter().map(|screen| {
                    let chosen = screen.key == settings.screen;
                    let key = screen.key;
                    choice(
                        screen.label,
                        chosen,
                        Box::new(move |settings| settings.screen = key.clone()),
                    )
                }))
                .collect(),
        };
        v_flex()
            .id("companion-menu")
            .flex_none()
            .w(ph_ui::rems_from_px(MENU.0))
            .p(ph_ui::rems_from_px(MENU.2))
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .children(rows)
            .into_any_element()
    }
}

impl Render for Companion {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // See-through, whatever the app's windows are made (they are made
        // opaque whenever the look changes, all of them): said again with
        // each drawing, which costs nothing when it already is.
        window.set_background_appearance(WindowBackgroundAppearance::Transparent);
        // Only what this window was opened for: what was said since comes
        // with the window made large enough to hold it. (This view is in
        // two windows for a moment when one takes the other's place.)
        let handle = window.window_handle();
        let layout = self
            .window
            .filter(|(shown, _)| *shown == handle)
            .map(|(_, layout)| layout)
            .or(self.opening)
            .unwrap_or(Layout {
                scale: self.settings.size,
                corner: self.settings.corner,
                screen: None,
                bubbles: 0,
                more: false,
                menu: None,
                rem: f32::from(cx.theme().font_size),
            });
        let left = layout.corner == Corner::BottomLeft;
        let over: Vec<AnyElement> = match (layout.menu, self.menu) {
            (Some(_), Some((page, _))) => vec![self.render_menu(page, cx)],
            _ => {
                let said = self.said();
                let more = said.len().saturating_sub(layout.bubbles);
                // The newest lowest, next to the character.
                let shown: Vec<Said> = said.into_iter().rev().take(layout.bubbles).rev().collect();
                let last = shown.len().saturating_sub(1);
                let mut over = Vec::new();
                if layout.more && more > 0 {
                    over.push(
                        div()
                            .flex_none()
                            .h(ph_ui::rems_from_px(MORE))
                            .px_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("+{more} more"))
                            .into_any_element(),
                    );
                }
                for (ix, said) in shown.into_iter().enumerate() {
                    over.push(self.render_bubble(said, ix == last, layout, cx));
                }
                over
            }
        };
        v_flex()
            .id("companion-window")
            .size_full()
            .font_family(cx.theme().font_family.clone())
            .justify_end()
            .when(left, |this| this.items_start())
            .when(!left, |this| this.items_end())
            .child(
                v_flex()
                    .flex_none()
                    .gap(px(GAP * layout.factor()))
                    .when(left, |this| this.items_start())
                    .when(!left, |this| this.items_end())
                    .children(over),
            )
            .child(self.render_character(layout, cx))
            .on_hover(cx.listener(|this, over: &bool, _, cx| this.hovered(*over, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_read_what_older_and_newer_builds_wrote() {
        let read: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(read, Settings::default());
        assert!(read.on, "on unless switched off");
        let read: Settings =
            serde_json::from_str(r#"{"character":"ninja","size":"large","hat":"top"}"#).unwrap();
        assert_eq!(read.character, Character::Ninja);
        assert_eq!(read.size, Scale::Large);
        // What this build does not know is written back.
        assert!(serde_json::to_string(&read).unwrap().contains("\"hat\""));
    }

    /// The window is as large as what it draws: the character with room
    /// to hop, and over it the bubbles there are, or the menu.
    #[test]
    fn the_window_is_as_large_as_what_it_draws() {
        let layout = Layout {
            scale: Scale::Medium,
            corner: Corner::BottomRight,
            screen: None,
            bubbles: 0,
            more: false,
            menu: None,
            rem: 16.,
        };
        assert_eq!(layout.size(), (64., 72.));
        let two = Layout {
            bubbles: 2,
            ..layout
        };
        assert_eq!(two.size(), (BUBBLE.0, 72. + 2. * BUBBLE.1 + GAP + TAIL));
        let menu = Layout {
            menu: Some(4),
            ..two
        };
        assert_eq!(menu.size(), (MENU.0, 72. + 4. * MENU.1 + 2. * MENU.2));
    }
}

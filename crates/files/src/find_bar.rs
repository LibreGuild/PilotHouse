//! Find and replace in the open file: a row over the editor.
//!
//! ⌘F opens it with the keyboard in it and what is selected in the file as
//! what to find; typing finds as it is typed, with how many there are and
//! which one the editor is on. Enter goes to the next, Shift+Enter to the
//! one before, Escape back to the file. The arrow beside the field opens
//! the second row, to replace the one at hand or all of them.
//!
//! The editor finds, highlights and replaces (its search session); this is
//! only where the words are typed. The library has a panel of its own for
//! that, which lost what was typed: it took each new search for a new
//! request to open, and selected the field's text again, so the first
//! letter typed was replaced by the second. This bar keeps the field its
//! own.

use gpui_kit::component::input::{EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Styled as _, Subscription, Window, div,
};

pub(crate) struct FindBar {
    editor: Entity<EditorState>,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    /// Capitals matter (they do not unless asked).
    match_case: bool,
    /// The row to replace with is open.
    replacing: bool,
    open: bool,
    _subscriptions: Vec<Subscription>,
}

impl FindBar {
    pub(crate) fn new(
        editor: Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
        let replacement = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with"));
        let subscriptions = vec![
            cx.subscribe_in(
                &query,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.find(cx),
                    InputEvent::PressEnter { shift, .. } => this.step(!*shift, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &replacement,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.replace(false, window, cx)
                    }
                },
            ),
            // The count follows the file as it is typed in.
            cx.observe(&editor, |_, _, cx| cx.notify()),
        ];
        Self {
            editor,
            query,
            replacement,
            match_case: false,
            replacing: false,
            open: false,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the bar (or, open already, comes back to it) with the keyboard
    /// in the field and its text selected, so typing replaces it. A
    /// selection in the file on one line is what to find.
    pub(crate) fn show(&mut self, replacing: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        self.replacing |= replacing;
        let selected = self.editor.read(cx).selected_text().to_string();
        let selected = (!selected.is_empty() && !selected.contains('\n')).then_some(selected);
        self.query.update(cx, |query, cx| {
            if let Some(selected) = selected {
                query.set_value(selected, window, cx);
            }
            query.focus(window, cx);
            query.select_all(window, cx);
        });
        self.find(cx);
    }

    /// Closes the bar: the file has the keyboard again, and its matches
    /// are no longer marked.
    pub(crate) fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.editor.update(cx, |editor, cx| {
            editor.close_search(cx);
            editor.focus(window, cx);
        });
        cx.notify();
    }

    /// Finds what the field says, as the field says it now.
    fn find(&mut self, cx: &mut Context<Self>) {
        let (query, insensitive) = (self.query.read(cx).value(), !self.match_case);
        self.editor.update(cx, |editor, cx| {
            editor.set_search_query(query.to_string(), insensitive, cx)
        });
        cx.notify();
    }

    /// Goes to the next match, or the one before.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            if forward {
                editor.next_search_match(cx);
            } else {
                editor.previous_search_match(cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    /// Replaces the match the editor is on (and goes to the next), or all.
    fn replace(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let with = self.replacement.read(cx).value();
        self.editor.update(cx, |editor, cx| {
            if all {
                editor.replace_all_search_matches(&with, window, cx);
            } else {
                editor.replace_current_search_match(&with, window, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.hide(window, cx);
        }
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (count, at) = {
            let matcher = &self.editor.read(cx).search_session().matcher;
            (matcher.len(), matcher.current().map(|ix| ix + 1))
        };
        let asked = !self.query.read(cx).value().is_empty();
        // How many, and which one: nothing while nothing is asked.
        let found = asked.then(|| match (count, at) {
            (0, _) => "No results".to_string(),
            (count, Some(at)) => format!("{at} of {count}"),
            (count, None) => format!("{count} found"),
        });
        let none = asked && count == 0;
        let replaceable = self.editor.read(cx).is_replaceable();
        v_flex()
            .id("find-bar")
            .flex_none()
            .w_full()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.background)
            .capture_key_down(cx.listener(Self::key_down))
            .child(
                h_flex()
                    .gap_1()
                    .when(replaceable, |this| {
                        this.child(
                            Button::new("find-replacing")
                                .ghost()
                                .xsmall()
                                .icon(if self.replacing {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .tooltip("Replace")
                                .accessibility_label("Replace")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.replacing = !this.replacing;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .max_w(ph_ui::rems_from_px(360.))
                            .child(Input::new(&self.query).small()),
                    )
                    .child(
                        Button::new("find-match-case")
                            .ghost()
                            .xsmall()
                            .label("Aa")
                            .selected(self.match_case)
                            .tooltip("Match case")
                            .accessibility_label("Match case")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.match_case = !this.match_case;
                                this.find(cx);
                            })),
                    )
                    .children(found.map(|found| {
                        div()
                            .flex_none()
                            .px_1()
                            .text_xs()
                            .text_color(if none {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(found)
                    }))
                    .child(
                        Button::new("find-previous")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronUp)
                            .disabled(count == 0)
                            .tooltip("Previous (Shift+Enter)")
                            .accessibility_label("Previous match")
                            .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
                    )
                    .child(
                        Button::new("find-next")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronDown)
                            .disabled(count == 0)
                            .tooltip("Next (Enter)")
                            .accessibility_label("Next match")
                            .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("find-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("Close (Esc)")
                            .accessibility_label("Close find")
                            .on_click(cx.listener(|this, _, window, cx| this.hide(window, cx))),
                    ),
            )
            .when(self.replacing && replaceable, |this| {
                this.child(
                    h_flex()
                        .gap_1()
                        // Under the field above it, past the arrow.
                        .pl(ph_ui::rems_from_px(26.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .max_w(ph_ui::rems_from_px(360.))
                                .child(Input::new(&self.replacement).small()),
                        )
                        .child(
                            Button::new("find-replace-one")
                                .outline()
                                .xsmall()
                                .label("Replace")
                                .disabled(count == 0)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.replace(false, window, cx)
                                })),
                        )
                        .child(
                            Button::new("find-replace-all")
                                .outline()
                                .xsmall()
                                .label("All")
                                .disabled(count == 0)
                                .tooltip("Replace all")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.replace(true, window, cx)
                                })),
                        ),
                )
            })
    }
}

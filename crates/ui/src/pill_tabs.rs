//! A row of pill tabs that fits the room it has: the views of a tool
//! (Git's Changes, Branch, History, Stashes). With room for every name they
//! all show; in a narrow pane the tabs not in front fold to their icons
//! (their names in tooltips), so none is cut off or pushed out of sight.
//! Without icons, or narrower still, the row scrolls sideways.

use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};

/// What a tab does when it is pressed.
type OnClick = Rc<dyn Fn(&mut Window, &mut App)>;

/// One tab of [`PillTabs`].
pub struct PillTab {
    id: SharedString,
    /// What the tab shows: its name, perhaps with a count.
    label: SharedString,
    /// Its name alone, for screen readers and the tooltip.
    name: SharedString,
    icon: Option<Icon>,
    selected: bool,
    on_click: OnClick,
    /// Closes the tab, for one that can be: a cross shows on it when it is
    /// pointed at.
    on_close: Option<OnClick>,
}

impl PillTab {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let label = label.into();
        Self {
            id: id.into(),
            name: label.clone(),
            label,
            icon: None,
            selected: false,
            on_click: Rc::new(on_click),
            on_close: None,
        }
    }

    /// The icon the tab folds to in a narrow pane.
    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// Its name without what `label` adds (a count).
    pub fn name(mut self, name: impl Into<SharedString>) -> Self {
        self.name = name.into();
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Makes the tab one that can be closed: pointed at, it shows a cross
    /// over its end, which does `on_close`.
    pub fn on_close(mut self, on_close: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(on_close));
        self
    }

    /// About how wide the tab is with its name, in pixels at the default
    /// interface size: the text at 14 px and its padding. (Its icon shows
    /// only once the row is folded, so it takes no room here: counting it
    /// folded rows whose names fitted.)
    fn full_width(&self) -> f32 {
        self.label.chars().count() as f32 * 7.6 + 20.
    }
}

#[derive(IntoElement)]
pub struct PillTabs {
    id: ElementId,
    tabs: Vec<PillTab>,
}

impl PillTabs {
    pub fn new(id: impl Into<ElementId>, tabs: Vec<PillTab>) -> Self {
        Self {
            id: id.into(),
            tabs,
        }
    }
}

impl PillTabs {
    /// About how wide `tabs` are with every name shown, in pixels at the
    /// default interface size: for a row that has more than the tabs, to
    /// know when it runs out of room.
    pub fn full_width(tabs: &[PillTab]) -> f32 {
        tabs.iter().map(PillTab::full_width).sum::<f32>() + 4. * tabs.len().saturating_sub(1) as f32
    }
}

impl RenderOnce for PillTabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (width, probe) = crate::measure::width_of(self.id.clone(), window, cx);
        // The names fit, with the gaps between the tabs?
        let needed = Self::full_width(&self.tabs);
        let fold = width.is_some_and(|width| crate::measure::design_px(width, window) < needed);
        let theme = cx.theme();
        h_flex()
            .id(self.id)
            .relative()
            .w_full()
            .min_w_0()
            .gap_1()
            // Narrower than even the folded tabs: they scroll.
            .overflow_x_scroll()
            .role(gpui_kit::accesskit::Role::TabList)
            .child(probe)
            .children(self.tabs.into_iter().map(|tab| {
                let folded = fold && !tab.selected && tab.icon.is_some();
                let (name, on_click) = (tab.name.clone(), tab.on_click.clone());
                // The cross lies over the tab's end and shows only while
                // the tab is pointed at: no tab is wider for having one.
                let group = SharedString::from(format!("pill-tab-{}", tab.id));
                let close = tab.on_close.clone().map(|on_close| {
                    let label = format!("Close {}", tab.name);
                    div()
                        .id(SharedString::from(format!("{}-close", tab.id)))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        // Over the tab's own padding, and a little past
                        // its edge: the name under it stays readable.
                        .right(gpui_kit::px(-5.))
                        .flex()
                        .items_center()
                        .rounded(theme.radius)
                        .bg(theme.secondary)
                        .text_color(theme.muted_foreground)
                        .hover(|style| style.text_color(theme.foreground))
                        .invisible()
                        .group_hover(group.clone(), |style| style.visible())
                        .role(gpui_kit::accesskit::Role::Button)
                        .aria_label(label.clone())
                        .child(Icon::new(gpui_kit::component::IconName::Close).xsmall())
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(label.clone())
                                .build(window, cx)
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_close(window, cx)
                        })
                });
                h_flex()
                    .id(tab.id)
                    .group(group)
                    .relative()
                    .flex_none()
                    .gap_1p5()
                    .px_2p5()
                    .py_1()
                    .rounded(theme.radius)
                    .text_sm()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .text_color(if tab.selected {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .when(tab.selected, |this| {
                        this.bg(theme.secondary)
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                    })
                    .when(!tab.selected, |this| {
                        this.hover(|style| style.text_color(theme.foreground))
                    })
                    .on_click(move |_, window, cx| on_click(window, cx))
                    .role(gpui_kit::accesskit::Role::Tab)
                    .aria_label(tab.name.clone())
                    // Shown only while there is room to spare, or the tab is
                    // in front: an icon beside every name would be clutter.
                    .when_some(tab.icon.filter(|_| fold), |this, icon| {
                        this.child(icon.small())
                    })
                    .when(!folded, |this| this.child(tab.label))
                    .when(folded, |this| {
                        this.tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(crate::tip(name.clone()))
                                .build(window, cx)
                        })
                    })
                    .children(close)
                    .test_support()
            }))
    }
}

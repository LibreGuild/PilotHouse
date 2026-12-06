//! The companion, seen from the window shell: what `ph_companion` cannot
//! do by itself and is lent here (its `Host`). Which chat a click on it
//! opens, how its window is made to look like the app's with no frame of
//! the system's, and its page in Settings.
//!
//! What it shows comes from `attention`, which looks at every chat and
//! agent once a second and tells it.

use gpui_kit::component::Icon;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem, SettingPage};
use gpui_kit::{App, SharedString, Window};
use ph_companion::{Character, Corner, Scale};
use ph_ui::Icons;

use crate::AppState;

/// Starts the companion where the build has it. Call once at startup.
pub(crate) fn install(cx: &mut App) {
    ph_companion::init(
        AppState::store(cx).clone(),
        ph_companion::Host { open, prepare },
        cx,
    );
}

/// A click on the companion: the app comes forward, on the chat it spoke
/// of when it spoke of one.
fn open(tag: Option<&str>, cx: &mut App) {
    cx.activate(true);
    match tag {
        Some(tag) => crate::schedules::open_from_notification(tag, cx),
        None => {
            if let Ok((handle, _)) = crate::main_workspace_or_open(cx) {
                _ = handle.update(cx, |_, window, _| window.activate_window());
            }
        }
    }
}

/// Its window takes the app's theme and sizes, has no frame or shadow of
/// the system's, and stays above the others.
fn prepare(window: &mut Window, cx: &mut App) {
    ph_theme::apply_appearance(&AppState::appearance(cx), Some(window), cx);
    without_shadow(window, cx);
    crate::quick_chat::stay_on_top(window);
}

/// macOS gives a window a shadow, and a window with a title bar (which a
/// GPUI window is, its bar hidden) round corners and a light line along
/// its top edge. Around a see-through window those are a frame around
/// nothing, with the character inside it: a box, then a line over its
/// head. This window has no shadow and no title bar at all.
#[cfg(target_os = "macos")]
fn without_shadow(window: &Window, cx: &mut App) {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    /// `NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel`:
    /// no title bar, and a click on it does not bring the app forward by
    /// itself.
    const BORDERLESS_PANEL: usize = 1 << 7;
    // The trait's: `Window` has a `window_handle` of its own (GPUI's id).
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    let view: *mut AnyObject = handle.ns_view.as_ptr().cast();
    // SAFETY: the view is the open window's own, on the main thread (GPUI
    // draws there). `window` is AppKit's; a view not in a window answers
    // nil, which is not kept. Keeping the window (a retain) lets it be
    // told below even if it was closed meanwhile.
    let ns_window: Option<Retained<AnyObject>> = unsafe {
        let ns_window: *mut AnyObject = msg_send![view, window];
        Retained::retain(ns_window)
    };
    let Some(ns_window) = ns_window else {
        return;
    };
    // Once the app is done with what it is doing now, not in the middle of
    // it: changing the style has AppKit tell the window that it changed
    // size, at once, and GPUI cannot take that in while it is opening the
    // window (it said so in the log, "RefCell already borrowed", with
    // every window opened).
    cx.foreground_executor()
        .spawn(async move {
            // SAFETY: on the main thread (the foreground executor's), to a
            // window kept alive above; `setStyleMask:` and `setHasShadow:`
            // are AppKit's, taking an unsigned integer and a boolean.
            unsafe {
                let _: () = msg_send![&*ns_window, setStyleMask: BORDERLESS_PANEL];
                let _: () = msg_send![&*ns_window, setHasShadow: false];
            }
        })
        .detach();
}

/// Elsewhere a window without a title bar has no frame to take off.
#[cfg(not(target_os = "macos"))]
fn without_shadow(_: &Window, _: &mut App) {}

/// A dropdown over one of the companion's choices.
fn choice<T: Copy + PartialEq + 'static>(
    all: &'static [T],
    label: fn(T) -> &'static str,
    get: fn(&ph_companion::Settings) -> T,
    set: fn(&mut ph_companion::Settings, T),
) -> SettingField<SharedString> {
    SettingField::dropdown(
        all.iter()
            .map(|value| (label(*value).into(), label(*value).into()))
            .collect(),
        move |cx| label(get(&ph_companion::settings(cx))).into(),
        move |picked, cx| {
            if let Some(value) = all
                .iter()
                .copied()
                .find(|value| label(*value) == picked.as_ref())
            {
                ph_companion::update_settings(cx, |settings| set(settings, value));
            }
        },
    )
}

/// The companion's page in Settings, in a build that has it; `screens` are
/// the screens there are as Settings opens.
pub(crate) fn settings_page(screens: &[ph_companion::Screen]) -> Option<SettingPage> {
    if !ph_brand::enabled(ph_brand::Feature::Companion) {
        return None;
    }
    let group = SettingGroup::new()
        .item(
            SettingItem::new(
                "Show the companion",
                SettingField::switch(
                    |cx| ph_companion::settings(cx).on,
                    |on, cx| ph_companion::update_settings(cx, |settings| settings.on = on),
                ),
            )
            .description(format!(
                "A small character in a corner of the screen, over every app, while {} runs: at rest until agents work, then in colour and moving, and it says so over its head when one needs you or is done. A click on it brings you there; a right click opens these choices where it stands.",
                ph_brand::NAME
            ))
            .keywords(["companion", "pet", "mascot", "pixel", "character", "notify"]),
        )
        .item(
            SettingItem::new(
                "Character",
                choice(
                    &Character::ALL,
                    Character::label,
                    |settings| settings.character,
                    |settings, character| settings.character = character,
                ),
            )
            .keywords(["companion", "dog", "duck", "cat", "ninja", "knight", "robot"]),
        )
        .item(
            SettingItem::new(
                "Size",
                choice(
                    &Scale::ALL,
                    Scale::label,
                    |settings| settings.size,
                    |settings, size| settings.size = size,
                ),
            )
            .keywords(["companion", "size"]),
        )
        .item(
            SettingItem::new(
                "Colour",
                choice(
                    &[false, true],
                    |always| {
                        if always {
                            "Always in colour"
                        } else {
                            "Grey at rest"
                        }
                    },
                    |settings| settings.colour_at_rest,
                    |settings, always| settings.colour_at_rest = always,
                ),
            )
            .description("Grey at rest says at a glance that nothing goes on; in colour it still stands still then.")
            .keywords(["companion", "colour", "color", "grey", "gray"]),
        )
        .item(
            SettingItem::new(
                "Corner",
                choice(
                    &Corner::ALL,
                    Corner::label,
                    |settings| settings.corner,
                    |settings, corner| settings.corner = corner,
                ),
            )
            .keywords(["companion", "corner", "position"]),
        )
        .item(
            SettingItem::new(
                "Screen",
                SettingField::dropdown(
                    screens
                        .iter()
                        .map(|screen| (screen.key.clone().into(), screen.label.clone().into()))
                        .collect(),
                    |cx| ph_companion::settings(cx).screen.into(),
                    |picked, cx| {
                        ph_companion::update_settings(cx, |settings| {
                            settings.screen = picked.to_string()
                        })
                    },
                ),
            )
            .description("Which screen it stands on, with more than one connected.")
            .keywords(["companion", "screen", "monitor", "display"]),
        )
        .item(
            SettingItem::new(
                "See it at work",
                SettingField::render(|_, _, _| {
                    Button::new("companion-try")
                        .small()
                        .outline()
                        .label("Show what it does")
                        .on_click(|_, _, cx| ph_companion::try_it(cx))
                }),
            )
            .description("For a quarter of a minute it does what it does when agents work, one needs you and one is done.")
            .keywords(["companion", "preview", "try", "demo"]),
        );
    Some(
        SettingPage::new("Companion")
            .icon(Icon::new(Icons::Sticker))
            .group(group),
    )
}

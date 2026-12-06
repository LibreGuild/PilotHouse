//! The bar at the bottom of the window. First what waits across every
//! workspace (tasks that need the user, are worked on, or finished unseen),
//! whatever is in front. Then, for the workspace in front: the git branch
//! (click for the branch picker), its folder, where its work runs when it
//! is on a network drive, how CI went for the commit checked out, the ports
//! its processes listen on, the Android device in use (its menu switches,
//! connects and opens Logcat). At the right, one small item for the agents'
//! limits: quiet while all is well, it names the limit that is close, and
//! opens what every agent has said of its own.

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    popover::Popover,
    status_bar::StatusBar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div,
};
use ph_ui::{Icons, MenuButton as _};

use crate::workspace::Workspace;

pub(crate) fn render(workspace: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    // The GitHub view and the Chats space have no folder to tell of.
    let space_entity = workspace
        .active_space()
        .filter(|space| {
            workspace.view() == crate::workspace::View::Workspaces
                && space.read(cx).project().is_workspace()
        })
        .cloned();
    let space = space_entity.as_ref().map(|space| space.read(cx));
    // Where the workspace is: its folder's name and how many more it has
    // (the full paths in the tooltip), or none.
    let folders = space
        .map(|space| space.project().folders())
        .unwrap_or_default();
    let path = space.map(|_| {
        let name = |folder: &std::path::Path| {
            folder
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| ph_ui::platform::display_path(folder))
        };
        match folders.len() {
            0 => "No folders".to_string(),
            1 => name(&folders[0]),
            n => format!(
                "{} + {} more folder{}",
                name(&folders[0]),
                n - 1,
                if n == 2 { "" } else { "s" }
            ),
        }
    });
    let full_paths: String = folders
        .iter()
        .map(|folder| ph_ui::platform::display_path(folder))
        .collect::<Vec<_>>()
        .join("\n");
    let stacks: Vec<&'static str> = space
        .map(|space| space.stacks().iter().map(|stack| stack.label()).collect())
        .unwrap_or_default();
    let drive = space.and_then(|space| drive_item(space, cx));
    let ci = space.and_then(|space| ci_item(space.signals().ci.as_ref(), cx));
    let ports = space.and_then(|space| ports_item(&space.signals().ports, cx));
    let merged = space
        .filter(|space| space.signals().merged_task)
        .map(|_| merged_item(cx));
    let branch = space_entity.and_then(|space| branch_item(&space, cx));
    let device = device_item(cx);

    StatusBar::new()
        // Part of the window's frame: clear, and no line over it.
        .bg(gpui_kit::transparent_black())
        .border_t_0()
        // The islands end a gap over it already: with room of its own
        // above as well, its text stood lower than the strip's middle and
        // the strip was taller than it needs to be.
        .pt_0()
        .left(
            h_flex()
                .gap_3()
                .min_w_0()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .children(tasks_item(workspace, cx))
                .children(branch)
                .children(merged)
                .children(ci)
                .child(
                    h_flex()
                        .id("status-folders")
                        .gap_1()
                        .min_w_0()
                        .when(!full_paths.is_empty(), |this| {
                            this.tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(ph_ui::tip(
                                    full_paths.clone(),
                                ))
                                .build(window, cx)
                            })
                        })
                        .when_some(path, |this, path| {
                            this.child(Icon::new(Icons::Folder).xsmall())
                                .child(div().truncate().child(path))
                        }),
                )
                .children(drive)
                .children(ports)
                .children(device),
        )
        .right(
            h_flex()
                .gap_3()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .children(agent_updates_item(cx))
                .child(usage_item(cx))
                .when(!stacks.is_empty(), |this| this.child(stacks.join(" · "))),
        )
}

/// The agents' CLIs that are behind their newest release, when any is
/// (`agent_updates`): how many, and a pop-up that updates each with the
/// agent's own updater, in a terminal where it is seen to run.
fn agent_updates_item(cx: &mut Context<Workspace>) -> Option<AnyElement> {
    use gpui_kit::component::v_flex;
    let behind = crate::agent_updates::behind(cx).to_vec();
    if behind.is_empty() {
        return None;
    }
    let label = match behind.len() {
        1 => "1 agent update".to_string(),
        n => format!("{n} agent updates"),
    };
    let workspace = cx.weak_entity();
    Some(
        Popover::new("agent-updates")
            .offset(ph_ui::POPUP_GAP)
            .anchor(gpui_kit::Anchor::BottomRight)
            .trigger(
                Button::new("status-agent-updates")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Icons::Download).xsmall())
                    .label(label)
                    .tooltip("Newer versions of the agents' CLIs"),
            )
            .content(move |_, _, cx| {
                let rows = behind.iter().map(|update| {
                    let (agent, workspace) = (update.agent, workspace.clone());
                    h_flex()
                        .gap_2()
                        .child(agent.mark(ph_ui::rems_from_px(16.)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_sm().child(agent.name))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!(
                                            "{} → {}",
                                            update.installed, update.latest
                                        )),
                                ),
                        )
                        .child(
                            Button::new(gpui_kit::SharedString::from(format!(
                                "agent-update-{}",
                                agent.id
                            )))
                            .small()
                            .outline()
                            // Its updater runs in a terminal; the row goes
                            // once the CLI says it is the newest.
                            .label(if crate::agent_updates::updating(agent.id, cx) {
                                "Updating…"
                            } else {
                                "Update"
                            })
                            .tooltip(ph_ui::tip(
                                crate::agent_updates::update_command(agent.id)
                                    .map(|command| format!("Runs `{command}` in a terminal"))
                                    .unwrap_or_default(),
                            ))
                            .on_click(move |_, window, cx| {
                                _ = workspace.update(cx, |workspace, cx| {
                                    workspace.update_agent_cli(agent, window, cx)
                                });
                            }),
                        )
                });
                v_flex()
                    .w(ph_ui::rems_from_px(340.))
                    .gap_3()
                    .p_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child("Agent updates"),
                            )
                            .child(
                                Button::new("agent-updates-check")
                                    .ghost()
                                    .xsmall()
                                    .icon(Icons::RotateCw)
                                    .loading(crate::agent_updates::looking(cx))
                                    .tooltip(ph_ui::tip(
                                        "Check again: asks each CLI its version and looks for newer ones",
                                    ))
                                    .accessibility_label("Check again")
                                    .on_click(|_, _, cx| crate::agent_updates::look(cx)),
                            ),
                    )
                    .children(rows)
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(concat!(
                                "Each runs the agent's own updater in a terminal of the workspace in front. This updates the CLI; a chat runs on the adapter this version of ",
                                ph_brand::name!(),
                                " was built with."
                            )),
                    )
            })
            .into_any_element(),
    )
}

/// What waits across every workspace, in a few words, whatever is in
/// front: how many tasks need the user (amber), are being worked on, or
/// finished and were not looked at. A click shows the Bridge. Nothing when
/// nothing is under way.
fn tasks_item(workspace: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let (needs_you, working) = crate::bridge::counts(workspace, cx);
    let unseen = crate::bridge::unseen(workspace);
    if needs_you + working + unseen == 0 {
        return None;
    }
    let theme = cx.theme();
    let part = |count: usize, one: &str, many: &str, color: gpui_kit::Hsla| {
        (count > 0).then(|| {
            div()
                .flex_none()
                .text_color(color)
                .child(format!("{count} {}", if count == 1 { one } else { many }))
        })
    };
    Some(
        h_flex()
            .id("status-tasks")
            .flex_none()
            .gap_2()
            .cursor_pointer()
            .hover(|style| style.text_color(theme.foreground))
            .tooltip(|window, cx| {
                gpui_kit::component::tooltip::Tooltip::new("Show the Bridge").build(window, cx)
            })
            .children(part(needs_you, "needs you", "need you", theme.warning))
            .children(part(working, "working", "working", theme.muted_foreground))
            .children(part(unseen, "to look at", "to look at", theme.success))
            .on_click(cx.listener(|workspace, _, window, cx| {
                workspace.set_view(crate::workspace::View::Bridge, window, cx)
            }))
            .into_any_element(),
    )
}

/// How close the agents are to their limits, as one item. Each agent's
/// windows used to stand here side by side, which showed one agent most of
/// the time (Codex writes its limits to its files, so they are always
/// known; Claude Code says its own only while it works; the others say
/// none) and would not have fitted five. So: *Usage* while all is well,
/// the limit that is close or reached when one is, and everything every
/// agent has said in a pop-up, with the way to the whole of *Usage*.
fn usage_item(cx: &mut Context<Workspace>) -> AnyElement {
    use gpui_kit::component::v_flex;
    use ph_agent::rate_limits::{Limit, LimitState, RateLimits};
    let limits = RateLimits::all(cx);
    let theme = cx.theme();
    let color_of = |state: LimitState| match state {
        LimitState::Reached => theme.danger,
        LimitState::Warning => theme.warning,
        LimitState::Fine => theme.muted_foreground,
    };
    let percent = |limit: &Limit| match (limit.used, limit.state) {
        (Some(used), _) => format!("{:.0}%", used * 100.0),
        (None, LimitState::Reached) => "reached".to_string(),
        (None, _) => "close".to_string(),
    };
    // The one that most needs saying: reached before close, then the fullest.
    let pressing = limits
        .iter()
        .flat_map(|(agent, windows)| windows.iter().map(move |limit| (*agent, limit)))
        .filter(|(_, limit)| limit.state != LimitState::Fine)
        .max_by(|(_, a), (_, b)| {
            a.state.cmp(&b.state).then(
                a.used
                    .unwrap_or(0.)
                    .partial_cmp(&b.used.unwrap_or(0.))
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
        });
    let (label, color) = match pressing {
        Some((agent, limit)) => (
            format!("{agent} {} {}", limit.window, percent(limit)),
            Some(color_of(limit.state)),
        ),
        None => ("Usage".to_string(), None),
    };
    // On the pointer: everything known, a line an agent.
    let tip = if limits.is_empty() {
        "The agents' limits and what they used".to_string()
    } else {
        limits
            .iter()
            .map(|(agent, windows)| {
                let windows = windows
                    .iter()
                    .map(|limit| format!("{} {}", limit.window, percent(limit)))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{agent}: {windows}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Popover::new("agent-usage")
        .offset(ph_ui::POPUP_GAP)
        .anchor(gpui_kit::Anchor::BottomRight)
        .trigger(
            Button::new("status-usage")
                .ghost()
                .xsmall()
                .icon(Icon::new(Icons::Gauge).xsmall())
                .label(label)
                .when_some(color, |this, color| this.text_color(color))
                .tooltip(ph_ui::tip(tip)),
        )
        .content(move |_, _, cx| {
            let limits = RateLimits::all(cx);
            let theme = cx.theme().clone();
            let color_of = |state: LimitState| match state {
                LimitState::Reached => theme.danger,
                LimitState::Warning => theme.warning,
                LimitState::Fine => theme.muted_foreground,
            };
            let agents = limits.iter().map(|(agent, windows)| {
                let spec = ph_agent::agents::AGENTS
                    .iter()
                    .find(|spec| spec.name == *agent);
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .children(spec.map(|spec| spec.mark(ph_ui::rems_from_px(16.))))
                            .child(div().text_sm().child(*agent)),
                    )
                    .children(windows.iter().map(|limit| {
                        let color = color_of(limit.state);
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .text_xs()
                                    .child(
                                        div()
                                            .w(ph_ui::rems_from_px(84.))
                                            .flex_none()
                                            .truncate()
                                            .text_color(theme.muted_foreground)
                                            .child(limit.window.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .h(ph_ui::rems_from_px(4.))
                                            .rounded_full()
                                            .bg(theme.muted)
                                            .child(
                                                div()
                                                    .h_full()
                                                    .rounded_full()
                                                    .w(gpui_kit::relative(
                                                        limit.used.unwrap_or(0.).clamp(0., 1.),
                                                    ))
                                                    .bg(if limit.state == LimitState::Fine {
                                                        theme.primary
                                                    } else {
                                                        color
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w(ph_ui::rems_from_px(52.))
                                            .flex_none()
                                            .text_right()
                                            .text_color(if limit.state == LimitState::Fine {
                                                theme.foreground
                                            } else {
                                                color
                                            })
                                            .child(match (limit.used, limit.state) {
                                                (Some(used), _) => format!("{:.0}%", used * 100.0),
                                                (None, LimitState::Reached) => "Reached".into(),
                                                (None, LimitState::Warning) => "Close".into(),
                                                (None, LimitState::Fine) => "–".into(),
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(crate::usage_view::resets(limit.resets_at)),
                            )
                    }))
            });
            // The agents that are installed and have said nothing, and why.
            let silent: Vec<&'static ph_agent::agents::AgentSpec> = ph_agent::agents::installed()
                .unwrap_or_default()
                .into_iter()
                .filter(|spec| !limits.iter().any(|(agent, _)| *agent == spec.name))
                .collect();
            let mut notes = Vec::new();
            if let Some(claude) = silent.iter().find(|spec| spec.id == "claude") {
                notes.push(format!(
                    "{} says its limits while it works, on a subscription: none yet.",
                    claude.name
                ));
            }
            let names: Vec<&str> = silent
                .iter()
                .filter(|spec| spec.id != "claude")
                .map(|spec| spec.name)
                .collect();
            // "Gemini CLI, Antigravity and Cline do not say…"
            let listed = match names.as_slice() {
                [] => None,
                [one] => Some(format!("{one} does")),
                [most @ .., last] => Some(format!("{} and {last} do", most.join(", "))),
            };
            if let Some(listed) = listed {
                notes.push(format!("{listed} not say how much is left."));
            }
            v_flex()
                .w(ph_ui::rems_from_px(320.))
                .gap_3()
                .p_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child("Agent limits"),
                )
                .when(limits.is_empty(), |this| {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("No agent has said how close it is to a limit yet."),
                    )
                })
                .children(agents)
                .children(notes.into_iter().map(|note| {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(note)
                }))
                .child(
                    h_flex().justify_end().child(
                        Button::new("status-usage-all")
                            .ghost()
                            .small()
                            .icon(Icons::ChartPie)
                            .label("All usage")
                            .tooltip(ph_ui::tip(
                                "Tokens and sessions by agent, workspace or model",
                            ))
                            .on_click(|_, window, cx| crate::usage_view::open(window, cx)),
                    ),
                )
        })
        .into_any_element()
}

/// CI of the commit checked out: a check when all passed, a spinner while
/// some run, red when one failed. Opens the failed (or running) check.
fn ci_item(ci: Option<&crate::signals::Ci>, cx: &Context<Workspace>) -> Option<AnyElement> {
    let ci = ci?;
    let theme = cx.theme();
    let (icon, label, color): (AnyElement, String, gpui_kit::Hsla) = if !ci.failed.is_empty() {
        (
            Icon::new(gpui_kit::component::IconName::CircleX)
                .xsmall()
                .text_color(theme.danger)
                .into_any_element(),
            format!("CI {} failed", ci.failed.len()),
            theme.danger,
        )
    } else if ci.pending > 0 {
        (
            ph_ui::Loader::new().xsmall().into_any_element(),
            "CI running".into(),
            theme.muted_foreground,
        )
    } else {
        (
            Icon::new(gpui_kit::component::IconName::CircleCheck)
                .xsmall()
                .text_color(theme.success)
                .into_any_element(),
            "CI".into(),
            theme.muted_foreground,
        )
    };
    let mut tip = format!(
        "Checks of the commit checked out: {} passed, {} running, {} failed",
        ci.passed,
        ci.pending,
        ci.failed.len()
    );
    for (name, _) in &ci.failed {
        tip.push_str(&format!("\n✕ {name}"));
    }
    let url = ci.url.clone();
    Some(
        h_flex()
            .id("status-ci")
            .gap_1()
            .text_color(color)
            .child(icon)
            .child(label)
            .when_some(url, |this, url| {
                this.cursor_pointer()
                    .on_click(move |_, _, cx| cx.open_url(&url))
            })
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(ph_ui::tip(tip.clone()))
                    .build(window, cx)
            })
            .into_any_element(),
    )
}

/// A task whose branch is merged: an offer to finish it.
fn merged_item(cx: &Context<Workspace>) -> AnyElement {
    Button::new("status-task-merged")
        .ghost()
        .xsmall()
        .icon(
            Icon::new(gpui_kit::component::IconName::CircleCheck)
                .xsmall()
                .text_color(cx.theme().success),
        )
        .label("Merged · Finish task")
        .tooltip(ph_ui::tip(
            "The task's branch is in its base: remove its worktree and workspace",
        ))
        .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::FinishTask), cx))
        .into_any_element()
}

/// The ports the workspace's processes listen on; opens the Run tool.
fn ports_item(ports: &[u16], _: &Context<Workspace>) -> Option<AnyElement> {
    if ports.is_empty() {
        return None;
    }
    let label = ports
        .iter()
        .take(2)
        .map(|port| format!(":{port}"))
        .chain((ports.len() > 2).then(|| format!("+{}", ports.len() - 2)))
        .collect::<Vec<_>>()
        .join(" ");
    Some(
        Button::new("status-ports")
            .ghost()
            .xsmall()
            .icon(Icon::new(Icons::Globe).xsmall())
            .label(label)
            .tooltip("Listening here: open, copy or stop in the Run tool")
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(crate::actions::ShowRuns), cx)
            })
            .into_any_element(),
    )
}

/// The Android device in use, once devices are used at all: its menu
/// switches devices, connects one, and opens Logcat or the Devices pane.
fn device_item(cx: &Context<Workspace>) -> Option<AnyElement> {
    if !ph_brand::enabled(ph_brand::Feature::Devices) {
        return None;
    }
    let manager = ph_devices::DeviceManager::existing(cx)?;
    let state = manager.read(cx);
    let device = state.selected().or_else(|| state.devices().first())?;
    let label = device.display_name();
    let icon = if device.emulator {
        Icons::TabletSmartphone
    } else {
        Icons::Smartphone
    };
    Some(
        Button::new("status-device")
            .ghost()
            .xsmall()
            .icon(Icon::new(icon).xsmall())
            .label(label)
            .tooltip("The device in use: switch, connect, Logcat")
            .menu(gpui_kit::Anchor::BottomLeft, move |menu, window, cx| {
                use gpui_kit::component::menu::PopupMenuItem;
                ph_devices::device_menu(menu, &manager, window, cx)
                    .separator()
                    // Not in a build whose brand leaves Logcat out.
                    .when(ph_brand::enabled(ph_brand::Feature::Logcat), |menu| {
                        menu.item(
                            PopupMenuItem::new("Logcat")
                                .icon(Icon::new(Icons::ScrollText))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(crate::actions::ShowLogcat), cx)
                                }),
                        )
                    })
                    .item(
                        PopupMenuItem::new("Devices")
                            .icon(Icon::new(Icons::TabletSmartphone))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(crate::actions::ShowDevices), cx)
                            }),
                    )
            })
            .into_any_element(),
    )
}

/// Where the workspace's work runs when its folder is on a network drive:
/// the server (mapped), or an offer to set that up. Opens Network drives.
fn drive_item(
    space: &crate::workspace_screen::WorkspaceScreen,
    cx: &Context<Workspace>,
) -> Option<AnyElement> {
    if !ph_brand::enabled(ph_brand::Feature::NetworkDrives) {
        return None;
    }
    let (label, tip, color) = if let Some(server) = space.server() {
        (
            format!("SSH · {}", server.mapping.host),
            format!(
                "Git, terminals and runs work on {} in {}. Files are read through the drive; agents run on this computer.",
                server.mapping.destination(),
                server.path
            ),
            cx.theme().info,
        )
    } else {
        let drive = space.network_drive()?;
        (
            "Network drive".to_string(),
            format!(
                "This folder is {}'s share “{}”. Set it up to run Git, terminals and runs on the server over SSH.",
                drive.server, drive.share
            ),
            cx.theme().muted_foreground,
        )
    };
    Some(
        Button::new("status-network-drive")
            .ghost()
            .xsmall()
            .icon(Icon::new(Icons::HardDrive).xsmall())
            .label(label)
            .text_color(color)
            .tooltip(ph_ui::tip(tip))
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(crate::actions::ShowNetworkDrives), cx)
            })
            .into_any_element(),
    )
}

/// The workspace's folders with a repository, over the branch picker: the
/// branches, fetch, pull and push under it are those of the one chosen (as
/// the Git tab's own folder choice, which this is the same as). Buttons in
/// a row, not a menu: a menu over the popover would close it.
fn git_folders_row(
    space: &gpui_kit::Entity<crate::workspace_screen::WorkspaceScreen>,
    folders: Vec<(usize, String)>,
    current: usize,
    cx: &gpui_kit::App,
) -> impl IntoElement {
    h_flex()
        .w(ph_ui::rems_from_px(420.))
        .flex_wrap()
        .gap_1()
        .px_2()
        .pt_2()
        .pb_1()
        .border_b_1()
        .border_color(cx.theme().border)
        .children(folders.into_iter().map(|(ix, name)| {
            let space = space.downgrade();
            Button::new(SharedString::from(format!("branch-folder-{name}")))
                .xsmall()
                .ghost()
                .selected(ix == current)
                .icon(IconName::Folder)
                .label(name)
                .on_click(move |_, window, cx| {
                    _ = space.update(cx, |space, cx| space.set_git_folder(ix, window, cx));
                })
        }))
}

/// Branch, ahead/behind and a running operation; opens the branch picker.
fn branch_item(
    space: &gpui_kit::Entity<crate::workspace_screen::WorkspaceScreen>,
    cx: &Context<Workspace>,
) -> Option<AnyElement> {
    let space_ref = space.read(cx);
    // With several folders, the branch names its folder.
    let folder = (space_ref.project().roots().len() > 1)
        .then(|| {
            space_ref
                .roots()
                .list()
                .get(space_ref.git_folder())
                .map(|root| root.name.clone())
        })
        .flatten();
    let repo = space_ref.repo_model()?.read(cx);
    // Only what it shows (the whole status lists every changed file).
    let status = repo.status()?;
    let (branch, head, ahead, behind) = (
        status.branch.clone(),
        status.head.clone(),
        status.ahead,
        status.behind,
    );
    let busy = repo.busy().cloned();
    let operation = repo.operation();
    let name = branch
        .or_else(|| head.map(|head| format!("({head})")))
        .unwrap_or_else(|| "no commits".into());
    let name = match folder {
        Some(folder) => format!("{folder} · {name}"),
        None => name,
    };
    let label = h_flex()
        .gap_1()
        .text_xs()
        .child(Icon::new(Icons::GitBranch).xsmall())
        .child(name)
        .when(ahead > 0, |this| this.child(format!("↑{ahead}")))
        .when(behind > 0, |this| this.child(format!("↓{behind}")))
        .when_some(operation, |this, operation| {
            this.child(
                div()
                    .text_color(cx.theme().warning)
                    .child(format!("{operation} in progress")),
            )
        })
        .when_some(busy, |this, busy| {
            this.child(ph_ui::Loader::new().xsmall()).child(busy)
        });
    let trigger = Button::new("status-branch")
        .ghost()
        .xsmall()
        .child(label)
        .tooltip("Branches, fetch, pull and push")
        .accessibility_label("Branch");
    let space = space.clone();
    Some(
        Popover::new("branch-picker")
            .offset(ph_ui::POPUP_GAP)
            .anchor(gpui_kit::Anchor::BottomLeft)
            .trigger(trigger)
            .content(move |_, window, cx| {
                let (picker, folders, current) = space.update(cx, |space, cx| {
                    (
                        space.branch_picker(window, cx),
                        space.git_folders(),
                        space.git_folder(),
                    )
                });
                picker.update(cx, |picker, cx| picker.focus_when_opened(window, cx));
                v_flex()
                    .when(!folders.is_empty(), |this| {
                        this.child(git_folders_row(&space, folders, current, cx))
                    })
                    .child(picker)
            })
            .into_any_element(),
    )
}

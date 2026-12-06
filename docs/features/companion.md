# The companion

Crate: `ph-companion` (`crates/companion`); lent what it needs by `crates/workspace/src/companion.rs`.

A small pixel-art character in a corner of the screen, over every app, for as long as PilotHouse runs. It is there for the moments you are somewhere else, in another window with an agent at work behind it:

| It | means |
|---|---|
| is grey and still | nothing is going on |
| is in colour and hops | agents are at work (a chat's turn, an agent's CLI, a review) |
| hops higher, with speech bubbles over its head | one of them needs you (a permission, a question), or a turn finished or stopped with an error |

**What it says** stands over its head as speech bubbles, the lowest with a tail that points at it: one for each chat, one on top of the other (three at most, then *+2 more*), each with the chat's name, what it asks or how it ended, and a dot (amber: waits for you; green: finished; red: stopped). A bubble comes up out of the character as it appears. One that says a chat waits stays while it waits; one that says how a turn ended goes after fourteen seconds. It speaks also of a chat you are looking at: it is the one that speaks, wherever your eyes are.

A click on a bubble brings PilotHouse forward on that chat; a click on the character does so for the newest, or brings the app forward as it is when it has nothing to say. The **×** on a bubble puts it away: a chat that goes on waiting is not announced again until it waits anew.

The system's notifications and the Dock's count are sent as before: the companion is beside them, in sight without opening anything.

## Its menu

A right click on the character opens its choices where it stands, in place of what it says: **Character**, **Size**, **Colour**, **Corner**, **Screen** (with more than one connected), each a page of choices with the one in use ticked; *Show what it does*; and *Hide the companion* (it comes back from Settings). A choice is made with a click and shows at once. The menu goes when a choice is made, on a click on the character, or a moment after the pointer left it.

## Settings

*Settings → Companion* (a page of its own):

- **Show the companion** (on unless switched off).
- **Character**: Dog, Duck, Cat, Ninja, Knight, Robot. All drawn for PilotHouse (`sprites.rs`): sixteen by sixteen squares, two poses each.
- **Size**: Small, Medium, Large (3, 4 and 6 pixels to a square, so the picture stays sharp).
- **Colour**: *Grey at rest* (the default: grey says at a glance that nothing goes on) or *Always in colour* (it still stands still at rest).
- **Corner**: bottom right (the default) or bottom left.
- **Screen**: which of the connected screens it stands on. The choice is kept by the system's lasting name for the screen; while that screen is away it stands on the main one.
- **Show what it does**: for a quarter of a minute it does what it does when agents work, one needs you and one is done (`ph_companion::try_it`), so a character can be seen at it before an agent next runs.

Kept in the setting `companion` (`ph_companion::Settings`; fields a build does not know are kept).

## How it is made

- **A window of its own**: borderless, see-through, above the others (`WindowKind::PopUp`; on Windows it is also made topmost), never taking the keyboard, and exactly as large as what it draws (the character with room over its head to hop in, and the bubbles or the menu there are: `Layout::size`), so it is in the way of nothing but itself. On macOS it is made a panel with no title bar and no shadow (`without_shadow`): a GPUI window has a title bar, hidden, and around a see-through window the system's round corners, top line and shadow drew a frame with the character inside. When what it draws changes size (a bubble comes or goes, the menu opens, a setting changes) a window of the new size is opened and the one before closed after it (`Companion::show`), so it is never gone in between. Where the last window closing ends the app (Windows, Linux), it closes with the last of the others.
- **What it shows is told to it.** `attention.rs`, which looks at every chat and terminal agent once a second for the notifications, hands the same look to `ph_companion::report`: how many are at work, who waits, what just ended.
- **Nothing ticks at rest.** The character moves on a timer of its own (a step every 280 ms) only while something is going on or said.
- **The pictures' colours are their own**, as an icon's are; at rest they are turned to greys (`sprites::at_rest`). The bubble takes the theme's.
- A build can leave it out: `companion` in `[features]` ([customizing](../customizing.md)).

## Not yet

- Dragging it to another place.
- More characters, and ones a user draws.

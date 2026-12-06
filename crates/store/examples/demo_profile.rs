//! Fills a throwaway profile with something to look at: two workspaces
//! with a little Git history and changes not committed, chats with what
//! was said in them, a finished review of those changes with findings,
//! and a few to-dos. For looking at the app when the profile it runs on
//! would otherwise be empty.
//!
//! ```sh
//! cargo run -p ph-store --example demo_profile -- /tmp/ph-demo
//! PILOTHOUSE_DATA_DIR=/tmp/ph-demo/profile PILOTHOUSE_NO_TOUR=1 cargo dev
//! ```
//!
//! Everything is made under the folder given (`profile/` for the app's
//! data, `work/` for the workspaces' folders), which is emptied first: it
//! must be a folder for this alone. Nothing runs an agent.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use ph_store::Store;
use ph_store::projects::ProjectId;
use ph_store::reviews::{Finding, PullRef};
use ph_store::sessions::SessionFacts;
use serde_json::json;

fn main() -> Result<()> {
    let root = PathBuf::from(
        std::env::args()
            .nth(1)
            .context("usage: demo_profile <an empty folder for the demo>")?,
    );
    if root.exists() {
        // Only a folder this made before is emptied.
        if !root.join("profile").is_dir() && std::fs::read_dir(&root)?.next().is_some() {
            bail!(
                "{} is not empty and not a demo made by this: nothing is removed",
                root.display()
            );
        }
        std::fs::remove_dir_all(&root)?;
    }
    let (profile, work) = (root.join("profile"), root.join("work"));
    std::fs::create_dir_all(&work)?;
    let store = Store::open(&profile.join("pilothouse.db"))?;

    let api = api_repo(&work.join("harbour-api"))?;
    let web = web_repo(&work.join("harbour-web"))?;
    let api_id = store.add_project(&api)?.id;
    let web_id = store.add_project(&web)?.id;

    api_chats(&store, api_id, &api)?;
    web_chats(&store, web_id)?;

    store.add_todo(
        Some(api_id),
        "Ask Maya which ports the pilots use at night",
        None,
    )?;
    store.add_todo(Some(api_id), "Write the migration for berth sizes", None)?;
    store.add_todo(Some(web_id), "Check the tide table on a phone", None)?;
    // The API workspace in front at the first start.
    store.touch_project(api_id)?;

    println!("The demo is in {}.", root.display());
    println!(
        "Start the app on it with:\n  PILOTHOUSE_DATA_DIR={} PILOTHOUSE_NO_TOUR=1 cargo dev",
        profile.display()
    );
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let done = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Demo",
            "-c",
            "user.email=demo@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .context("running git")?;
    if !done.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&done.stderr)
        );
    }
    Ok(())
}

fn write(dir: &Path, name: &str, text: &str) -> Result<()> {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)?;
    Ok(())
}

/// A small Rust service: three commits, a branch, and changes not
/// committed for the Git tab to show.
fn api_repo(dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    git(dir, &["init", "-q", "-b", "main"])?;
    write(
        dir,
        "README.md",
        "# Harbour API\n\nBerths, arrivals and tides for the harbour office.\n\n## Run it\n\n```sh\ncargo run\n```\n\n## What it serves\n\n| Path | What |\n|---|---|\n| `/berths` | Every berth and who lies in it |\n| `/arrivals` | Ships expected today |\n| `/tides` | High and low water |\n\n- [x] Berths\n- [x] Arrivals\n- [ ] Tides for the week\n",
    )?;
    write(
        dir,
        "Cargo.toml",
        "[package]\nname = \"harbour-api\"\nversion = \"0.3.0\"\nedition = \"2024\"\n",
    )?;
    write(
        dir,
        "src/main.rs",
        "mod arrivals;\nmod berths;\n\nfn main() {\n    let berths = berths::all();\n    println!(\"{} berths\", berths.len());\n    for ship in arrivals::today() {\n        println!(\"{} at {}\", ship.name, ship.hour);\n    }\n}\n",
    )?;
    write(
        dir,
        "src/berths.rs",
        "pub struct Berth {\n    pub number: u32,\n    pub length: u32,\n    pub ship: Option<String>,\n}\n\npub fn all() -> Vec<Berth> {\n    (1..=12)\n        .map(|number| Berth {\n            number,\n            length: 80 + number * 10,\n            ship: None,\n        })\n        .collect()\n}\n",
    )?;
    write(
        dir,
        "src/arrivals.rs",
        "pub struct Arrival {\n    pub name: String,\n    pub hour: u32,\n    pub length: u32,\n}\n\npub fn today() -> Vec<Arrival> {\n    vec![\n        Arrival { name: \"Marit\".into(), hour: 6, length: 120 },\n        Arrival { name: \"Oda\".into(), hour: 14, length: 95 },\n    ]\n}\n",
    )?;
    git(dir, &["add", "-A"])?;
    git(dir, &["commit", "-q", "-m", "Berths and arrivals"])?;
    write(
        dir,
        "docs/berths.md",
        "# Berths\n\nTwelve berths, numbered from the harbour mouth. A ship fits a berth at least as long as she is.\n",
    )?;
    git(dir, &["add", "-A"])?;
    git(dir, &["commit", "-q", "-m", "Say how berths are numbered"])?;
    git(dir, &["switch", "-q", "-c", "feature/assign-berths"])?;
    write(
        dir,
        "src/assign.rs",
        "use crate::arrivals::Arrival;\nuse crate::berths::Berth;\n\n/// The first free berth long enough for `ship`.\npub fn berth_for<'a>(ship: &Arrival, berths: &'a [Berth]) -> Option<&'a Berth> {\n    berths\n        .iter()\n        .find(|berth| berth.ship.is_none() && berth.length >= ship.length)\n}\n",
    )?;
    git(dir, &["add", "-A"])?;
    git(dir, &["commit", "-q", "-m", "Find a berth for an arrival"])?;
    // Not committed: what the Git tab and the review are about.
    write(
        dir,
        "src/assign.rs",
        "use crate::arrivals::Arrival;\nuse crate::berths::Berth;\n\n/// The first free berth long enough for `ship`.\npub fn berth_for<'a>(ship: &Arrival, berths: &'a [Berth]) -> Option<&'a Berth> {\n    berths\n        .iter()\n        .find(|berth| berth.ship.is_none() && berth.length > ship.length)\n}\n\n/// Gives every arrival a berth, in the order they come in.\npub fn assign(arrivals: &[Arrival], berths: &mut [Berth]) {\n    for ship in arrivals {\n        let number = berth_for(ship, berths).unwrap().number;\n        berths[number as usize].ship = Some(ship.name.clone());\n    }\n}\n",
    )?;
    write(
        dir,
        "src/main.rs",
        "mod arrivals;\nmod assign;\nmod berths;\n\nfn main() {\n    let mut berths = berths::all();\n    assign::assign(&arrivals::today(), &mut berths);\n    for berth in berths.iter().filter(|berth| berth.ship.is_some()) {\n        println!(\"{}: {}\", berth.number, berth.ship.as_deref().unwrap_or_default());\n    }\n}\n",
    )?;
    write(
        dir,
        "notes.md",
        "# Notes\n\n- The night pilots want the long berths kept free.\n- Ask about the ferry's own berth.\n",
    )?;
    Ok(dir.to_path_buf())
}

/// A small web front: one commit and a page.
fn web_repo(dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    git(dir, &["init", "-q", "-b", "main"])?;
    write(
        dir,
        "README.md",
        "# Harbour Web\n\nThe harbour office's board: who lies where, who comes in, and the tide.\n\nOpen `index.html` in a browser.\n",
    )?;
    write(
        dir,
        "index.html",
        "<!doctype html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"utf-8\">\n  <title>Harbour board</title>\n  <link rel=\"stylesheet\" href=\"board.css\">\n</head>\n<body>\n  <h1>Harbour board</h1>\n  <ul id=\"berths\"></ul>\n  <script src=\"board.js\"></script>\n</body>\n</html>\n",
    )?;
    write(
        dir,
        "board.css",
        "body { font-family: system-ui, sans-serif; margin: 2rem; }\nli { padding: 0.25rem 0; }\n.free { color: #2a7; }\n",
    )?;
    write(
        dir,
        "board.js",
        "const berths = [\n  { number: 1, ship: 'Marit' },\n  { number: 2, ship: null },\n  { number: 3, ship: 'Oda' },\n];\n\nconst list = document.getElementById('berths');\nfor (const berth of berths) {\n  const row = document.createElement('li');\n  row.textContent = `${berth.number}: ${berth.ship ?? 'free'}`;\n  if (!berth.ship) row.className = 'free';\n  list.append(row);\n}\n",
    )?;
    git(dir, &["add", "-A"])?;
    git(dir, &["commit", "-q", "-m", "The board"])?;
    write(
        dir,
        "board.css",
        "body { font-family: system-ui, sans-serif; margin: 2rem; max-width: 40rem; }\nli { padding: 0.25rem 0; border-bottom: 1px solid #ddd; }\n.free { color: #2a7; }\n",
    )?;
    Ok(dir.to_path_buf())
}

/// Adds a chat with what was said in it; its id.
fn chat(
    store: &Store,
    project: ProjectId,
    title: &str,
    agent: &str,
    said: &[serde_json::Value],
    facts: Option<SessionFacts>,
) -> Result<i64> {
    let session = store.create_session(project, title, agent)?;
    let mut last = None;
    for entry in said {
        let role = if entry["entry"] == "user" {
            "user"
        } else {
            "agent"
        };
        store.append_message(session.id, role, &entry.to_string())?;
        if entry["entry"] == "agent" {
            last = entry["text"].as_str().and_then(|text| text.lines().next());
        }
    }
    store.set_session_line(session.id, last)?;
    if let Some(facts) = facts {
        store.set_session_facts(session.id, &facts)?;
    }
    Ok(session.id)
}

fn user(text: &str) -> serde_json::Value {
    json!({ "entry": "user", "text": text, "attachments": [] })
}

fn agent(text: &str) -> serde_json::Value {
    json!({ "entry": "agent", "text": text })
}

fn ran(id: &str, command: &str, output: &str, exit: i32) -> serde_json::Value {
    json!({
        "entry": "tool", "id": id, "title": command, "kind": "execute",
        "status": if exit == 0 { "done" } else { "failed" },
        "output": output, "diffs": [], "run": { "exit": exit },
    })
}

fn read(id: &str, file: &str) -> serde_json::Value {
    json!({
        "entry": "tool", "id": id, "title": format!("Read {file}"), "kind": "read",
        "status": "done", "output": "", "diffs": [],
    })
}

fn plan(items: &[(&str, &str)]) -> serde_json::Value {
    json!({
        "entry": "plan",
        "items": items
            .iter()
            .map(|(content, status)| json!({ "content": content, "status": status }))
            .collect::<Vec<_>>(),
    })
}

fn api_chats(store: &Store, project: ProjectId, root: &Path) -> Result<()> {
    chat(
        store,
        project,
        "How are berths numbered?",
        "claude",
        &[
            user("How are the berths numbered, and where is that decided?"),
            read("t1", "src/berths.rs"),
            read("t2", "docs/berths.md"),
            agent(
                "From the harbour mouth, **1 to 12**.\n\n- `berths::all` in `src/berths.rs` makes them: berth *n* is `80 + n × 10` metres long, so berth 1 is 90 m and berth 12 is 200 m.\n- `docs/berths.md` says the same in words, and that a ship fits a berth at least as long as she is.\n\nNothing else numbers them: the web board has its own list in `board.js`.",
            ),
        ],
        None,
    )?;
    chat(
        store,
        project,
        "Assign arrivals to berths",
        "claude",
        &[
            user(
                "Give every arrival of today a berth, in the order they come in, and print who lies where.",
            ),
            plan(&[
                ("Read how berths and arrivals are kept", "completed"),
                ("Add `assign` beside `berth_for`", "completed"),
                ("Print the berths taken in `main`", "completed"),
                ("Run it", "completed"),
            ]),
            read("t1", "src/assign.rs"),
            read("t2", "src/main.rs"),
            ran("t3", "cargo run -q", "1: Marit\n2: Oda", 0),
            agent(
                "Every arrival now gets the first free berth long enough for her:\n\n- `assign::assign` goes through the arrivals in order and marks the berth it finds as taken.\n- `main` prints the berths that have a ship.\n\n```\n1: Marit\n2: Oda\n```\n\nNot committed yet: `src/assign.rs` and `src/main.rs` are changed, in the Git tab.",
            ),
        ],
        Some(SessionFacts {
            files: 2,
            added: 14,
            removed: 5,
            commands: 1,
            ..SessionFacts::default()
        }),
    )?;
    // A review of what is not committed, finished, with what it found.
    let pull = PullRef {
        host: "local".into(),
        owner: project.to_string(),
        repo: "feature/assign-berths".into(),
        number: 0,
    };
    let review = store.create_pr_run(
        project,
        &pull,
        "Your changes on feature/assign-berths",
        "",
        "self",
        "Claude Code",
    )?;
    let finding = |label: &str,
                   severity: &str,
                   line: u64,
                   title: &str,
                   body: &str,
                   fix: &str,
                   code: &str,
                   evidence: &str| Finding {
        review_id: review.id,
        key: label.to_lowercase(),
        label: label.into(),
        severity: severity.into(),
        path: "src/assign.rs".into(),
        line: Some(line),
        end_line: Some(line),
        title: title.into(),
        body: body.into(),
        evidence: evidence.into(),
        suggestion: fix.into(),
        suggested_code: code.into(),
        status: "open".into(),
        first_round: 1,
        verified: true,
        agents: "Claude Code".into(),
        ..Finding::default()
    };
    let findings = [
        finding(
            "F1",
            "critical",
            15,
            "A ship is put in the berth after the one that was found for her",
            "**What happens:** `assign` uses the berth's number as its place in the list (`berths[number as usize]`). Berths are numbered from 1 and the list from 0, so the ship lands one berth further on.\n\n**Why it matters:** the board shows every ship in the wrong berth, and the last berth takes the app down: berth 12 is place 12 of a list that ends at 11.\n\n**Example:** *Marit* is found berth 1 and is written into berth 2.",
            "Mark the berth that was found, not the one its number points at.",
            "        if let Some(berth) = berths\n            .iter_mut()\n            .find(|berth| berth.ship.is_none() && berth.length >= ship.length)\n        {\n            berth.ship = Some(ship.name.clone());\n        }",
            "        berths[number as usize].ship = Some(ship.name.clone());",
        ),
        finding(
            "F2",
            "major",
            14,
            "An arrival with no berth long enough stops the app",
            "**What happens:** `berth_for(ship, berths).unwrap()` ends the program when no free berth is long enough.\n\n**Why it matters:** on a full day the harbour office gets no board at all, instead of a board with one ship still waiting.\n\n**Example:** a 210 m ship: the longest berth is 200 m.",
            "Leave her without a berth and say so, in place of `unwrap`.",
            "",
            "        let number = berth_for(ship, berths).unwrap().number;",
        ),
        finding(
            "F3",
            "minor",
            8,
            "A ship exactly as long as a berth no longer fits it",
            "**What happens:** the test became `berth.length > ship.length`; it was `>=`.\n\n**Why it matters:** `docs/berths.md` says a ship fits a berth *at least* as long as she is. A 90 m ship is now sent past the 90 m berth.",
            "Put `>=` back.",
            "        .find(|berth| berth.ship.is_none() && berth.length >= ship.length)",
            "        .find(|berth| berth.ship.is_none() && berth.length > ship.length)",
        ),
    ];
    let session = chat(
        store,
        project,
        "Review of my changes",
        "claude",
        &[
            user("Review the changes not committed on feature/assign-berths (round 1)."),
            read("t1", "src/assign.rs"),
            ran("t2", "git diff", "", 0),
            agent(
                "Three findings: the berth written to is not the one found, an arrival without a berth stops the app, and a ship as long as a berth no longer fits it.",
            ),
            json!({ "entry": "review", "review_id": review.id }),
        ],
        None,
    )?;
    store.set_pr_review_session(review.id, session)?;
    store.set_session_place(session, "review", Some(&root.to_string_lossy()))?;
    store.finish_pr_review(
        review.id,
        "The berth written to is not the one found, and an arrival that fits nowhere stops the app.",
        "request_changes",
        &findings,
    )?;
    Ok(())
}

fn web_chats(store: &Store, project: ProjectId) -> Result<()> {
    chat(
        store,
        project,
        "Make the board easier to read",
        "codex",
        &[
            user("The rows of the board run together. Make it easier to read, nothing fancy."),
            read("t1", "board.css"),
            agent(
                "A line under each row and a column no wider than is read comfortably:\n\n```css\nbody { max-width: 40rem; }\nli { border-bottom: 1px solid #ddd; }\n```\n\nOnly `board.css` changed. Open `index.html` to see it.",
            ),
        ],
        Some(SessionFacts {
            files: 1,
            added: 2,
            removed: 2,
            ..SessionFacts::default()
        }),
    )?;
    chat(
        store,
        project,
        "Where do the berths come from?",
        "claude",
        &[
            user("Where does the board get its berths?"),
            read("t1", "board.js"),
            agent(
                "From a list written into `board.js`: three berths, two of them taken. It does not ask the API yet, so what it shows is not what `harbour-api` has.",
            ),
        ],
        None,
    )?;
    Ok(())
}

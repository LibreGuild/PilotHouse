//! Which Codex a chat runs.
//!
//! A chat talks to Codex through its ACP adapter, an npm package that
//! carries a Codex of its own: the one that was newest when that version of
//! the adapter was released, kept by `npx` as it was first downloaded. Codex
//! knows the models of its own build (and asks OpenAI for them as that
//! build). So a chat on the adapter's Codex offered the models of some
//! months ago while `codex` in a terminal, kept up to date, had today's: a
//! model chosen there showed in the chat as a bare name, and a message to
//! it failed ("Model metadata not found", `model_not_found`).
//!
//! The adapter is therefore told to run the user's own Codex (`CODEX_PATH`,
//! which it reads) whenever that one is at least as new as the adapter's:
//! a chat then has the models the terminal has, also after OpenAI next
//! changes them, with no new PilotHouse. An older Codex is left alone (the
//! adapter may ask it for what it cannot do yet), and so is one that does
//! not say its version: the adapter's own runs then, as before.
//!
//! `CODEX_PATH` set by the user (in their shell, or for the agent in
//! Settings → Agents) is theirs to keep: a path names the Codex to run, an
//! empty value the adapter's own.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::agents::CODEX_CARRIED;

/// The variable the adapter reads the Codex to run from.
const PATH_VARIABLE: &str = "CODEX_PATH";

/// The longest Codex gets to say its version.
const VERSION_WAIT: Duration = Duration::from_secs(5);

/// Adds to `vars` (what the adapter is started with so far) the user's own
/// Codex for it to run, when that is the one to run and the user did not
/// say which themselves, in `vars` or in `set` (what is put over `vars`
/// next). Blocking: Codex is asked its version, so call it where the agent
/// is started, off the UI thread.
pub(crate) fn run_own(vars: &mut HashMap<String, String>, set: &[(String, String)]) {
    let named = |name: &str| same_variable(name, PATH_VARIABLE);
    if vars.keys().any(|name| named(name)) || set.iter().any(|(name, _)| named(name)) {
        return;
    }
    let Some(program) = ph_env::which("codex") else {
        return;
    };
    let version = said_version(&program);
    if at_least(version, CODEX_CARRIED) {
        tracing::info!(
            "Codex chats run {} ({version:?}), not the adapter's own ({CODEX_CARRIED:?})",
            program.display()
        );
        vars.insert(
            PATH_VARIABLE.to_string(),
            program.to_string_lossy().into_owned(),
        );
    } else {
        tracing::info!(
            "Codex chats run the adapter's own Codex ({CODEX_CARRIED:?}): {} is {version:?}",
            program.display()
        );
    }
}

/// Whether two names are one environment variable: Windows does not tell
/// upper from lower case in them.
fn same_variable(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Whether a Codex of version `own` is run in place of the adapter's
/// (`carried`): when it is as new or newer. One that did not say its
/// version is not.
fn at_least(own: Option<[u64; 3]>, carried: [u64; 3]) -> bool {
    own.is_some_and(|own| own >= carried)
}

/// The version `program --version` says, when it answers in time.
fn said_version(program: &Path) -> Option<[u64; 3]> {
    let mut child = ph_env::command(program)
        .arg("--version")
        .env_clear()
        .envs(ph_env::shell_env())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // One that hangs (waits for a terminal, a network) is not waited for.
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < VERSION_WAIT => {
                std::thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut said = String::new();
    use std::io::Read as _;
    child.stdout.take()?.read_to_string(&mut said).ok()?;
    version_in(&said)
}

/// The first version (`1.2.3`) in what Codex printed: `codex-cli 0.172.0`,
/// or `0.176.0-alpha.25` (a build on the way to that version counts as it).
fn version_in(text: &str) -> Option<[u64; 3]> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '+'))
        .find_map(|word| {
            let core = word
                .trim_start_matches('v')
                .split(['-', '+'])
                .next()
                .unwrap_or_default();
            let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
            let version = [parts.next()??, parts.next()??, parts.next()??];
            parts.next().is_none().then_some(version)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_codex_says() {
        assert_eq!(version_in("codex-cli 0.172.0\n"), Some([0, 172, 0]));
        assert_eq!(version_in("codex-cli 0.176.0-alpha.25"), Some([0, 176, 0]));
        assert_eq!(version_in("v1.2.3"), Some([1, 2, 3]));
        // A line of its own after other lines (a wrapper script's notice).
        assert_eq!(
            version_in("warning: config is old\ncodex-cli 0.174.1"),
            Some([0, 174, 1])
        );
        assert_eq!(version_in("codex-cli"), None);
        assert_eq!(version_in("1.2"), None);
        assert_eq!(version_in("1.2.3.4"), None);
        assert_eq!(version_in(""), None);
    }

    #[cfg(unix)]
    #[test]
    fn asks_a_program_its_version() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("ph-codex-version-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let codex = script(
            "codex",
            r#"[ "$1" = --version ] && echo "codex-cli 0.200.1""#,
        );
        assert_eq!(said_version(&codex), Some([0, 200, 1]));
        // One that says nothing of the kind, and one that is not there.
        assert_eq!(said_version(&script("mute", "exit 1")), None);
        assert_eq!(said_version(&dir.join("missing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_newer_codex_is_the_one_run() {
        let carried = [0, 172, 0];
        // The user's own, when it is as new as the adapter's or newer.
        assert!(at_least(Some([0, 172, 0]), carried));
        assert!(at_least(Some([0, 174, 0]), carried));
        assert!(at_least(Some([1, 0, 0]), carried));
        // An older one, or one that did not say: the adapter's own.
        assert!(!at_least(Some([0, 171, 9]), carried));
        assert!(!at_least(Some([0, 9, 200]), carried));
        assert!(!at_least(None, carried));
    }

    #[test]
    fn a_codex_the_user_named_is_kept() {
        // Named in what the adapter starts with (the user's shell).
        let mut vars = HashMap::from([(PATH_VARIABLE.to_string(), "/opt/codex".to_string())]);
        run_own(&mut vars, &[]);
        assert_eq!(vars[PATH_VARIABLE], "/opt/codex");
        // Named for the agent in Settings, also as "the adapter's own" (an
        // empty value): nothing is put under it.
        let mut vars = HashMap::new();
        run_own(&mut vars, &[(PATH_VARIABLE.to_string(), String::new())]);
        assert!(vars.is_empty());
        assert!(same_variable("CODEX_PATH", "CODEX_PATH"));
        assert_eq!(same_variable("codex_path", "CODEX_PATH"), cfg!(windows));
    }
}

//! Branches: list, switch, create, rename, merge, delete, and syncing with
//! the remote.

use std::path::Path;

use anyhow::Result;

use crate::check_name;
use crate::run::git;

#[derive(Debug, Clone, PartialEq)]
pub struct Branch {
    /// `main`, or `origin/main` for a remote branch.
    pub name: String,
    pub remote: bool,
    pub current: bool,
    pub upstream: Option<String>,
    /// Commits it has that its upstream has not, and the other way round.
    pub ahead: usize,
    pub behind: usize,
    /// Unix time of the tip commit.
    pub updated: i64,
    pub subject: String,
}

/// Local branches, then remote ones, most recently updated first.
pub fn branches(root: &Path) -> Result<Vec<Branch>> {
    let out = git(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(refname:short)%00%(HEAD)%00%(upstream:short)%00%(upstream:track)%00%(committerdate:unix)%00%(contents:subject)",
            "refs/heads",
            "refs/remotes",
        ],
    )?;
    let mut list: Vec<Branch> = out.lines().filter_map(parse_branch).collect();
    list.sort_by_key(|branch| branch.remote);
    Ok(list)
}

fn parse_branch(line: &str) -> Option<Branch> {
    let mut fields = line.split('\0');
    let full = fields.next()?;
    let name = fields.next()?.to_string();
    // `refs/remotes/origin/HEAD` points at a branch already listed.
    if full.ends_with("/HEAD") {
        return None;
    }
    let current = fields.next()? == "*";
    let upstream = fields
        .next()
        .filter(|up| !up.is_empty())
        .map(str::to_string);
    // `[ahead 2, behind 1]`, `[gone]`, or nothing when they are level.
    let track = fields.next()?;
    Some(Branch {
        remote: full.starts_with("refs/remotes/"),
        name,
        current,
        upstream,
        ahead: count(track, "ahead "),
        behind: count(track, "behind "),
        updated: fields.next()?.parse().unwrap_or(0),
        subject: fields.next().unwrap_or_default().to_string(),
    })
}

/// The number after `word` in a branch's tracking note (0 without it).
fn count(track: &str, word: &str) -> usize {
    track
        .split_once(word)
        .map(|(_, rest)| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(0)
}

/// Switches to `name`. A remote branch (`origin/x`) gets a local tracking
/// branch `x`, or switches to `x` if it exists already.
pub fn switch(root: &Path, name: &str, remote: bool) -> Result<()> {
    check_name("branch", name)?;
    if remote {
        let local = name.split_once('/').map(|(_, rest)| rest).unwrap_or(name);
        let exists = git(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{local}"),
            ],
        )
        .is_ok();
        if exists {
            return git(root, &["switch", local]).map(|_| ());
        }
        return git(root, &["switch", "--track", name]).map(|_| ());
    }
    git(root, &["switch", name]).map(|_| ())
}

/// Creates `name` at `start` (HEAD by default) and switches to it.
pub fn create(root: &Path, name: &str, start: Option<&str>) -> Result<()> {
    check_name("branch", name)?;
    git(root, &["check-ref-format", "--branch", name])?;
    // A new branch made from `origin/main` is not `main`'s: left to itself
    // Git has it track that, so it reads as behind it and a push is refused.
    let mut args = vec!["switch", "--no-track", "-c", name];
    if let Some(start) = start {
        check_name("start point", start)?;
        args.push(start);
    }
    git(root, &args).map(|_| ())
}

/// Deletes a local branch; `force` also deletes unmerged work.
pub fn delete(root: &Path, name: &str, force: bool) -> Result<()> {
    check_name("branch", name)?;
    git(
        root,
        &["branch", if force { "-D" } else { "-d" }, "--", name],
    )
    .map(|_| ())
}

/// Renames the local branch `from` to `to`.
pub fn rename(root: &Path, from: &str, to: &str) -> Result<()> {
    check_name("branch", from)?;
    check_name("branch", to)?;
    git(root, &["check-ref-format", "--branch", to])?;
    git(root, &["branch", "-m", "--", from, to]).map(|_| ())
}

/// Whether every commit of `name` is in the branch checked out: deleting it
/// loses nothing.
pub fn is_merged(root: &Path, name: &str) -> bool {
    check_name("branch", name).is_ok()
        && git(root, &["merge-base", "--is-ancestor", name, "HEAD"]).is_ok()
}

/// Merges `name` into the branch checked out. With conflicts Git stops in
/// the merge, for the user to resolve them (the Git view shows them).
pub fn merge(root: &Path, name: &str) -> Result<()> {
    check_name("branch", name)?;
    git(root, &["merge", "--no-edit", name]).map(|_| ())
}

pub fn fetch(root: &Path) -> Result<()> {
    git(root, &["fetch", "--all", "--prune", "--quiet"]).map(|_| ())
}

/// Fast-forwards to the upstream; refuses to create a merge commit.
pub fn pull(root: &Path) -> Result<()> {
    git(root, &["pull", "--ff-only", "--quiet"]).map(|_| ())
}

/// Pushes the current branch, setting its upstream on the first push.
///
/// A branch whose upstream has another name (one made from `origin/main`,
/// which Git sets to track it) is pushed under its own name and tracks that
/// from then on: a plain `git push` refuses it ("the upstream branch of
/// your current branch does not match the name of your current branch"),
/// and pushing it onto the branch it was made from is not what anyone who
/// named a new branch meant. Whoever set `push.default` to something else
/// said how they want it, and Git does that.
pub fn push(root: &Path, has_upstream: bool) -> Result<()> {
    if has_upstream && !upstream_named_otherwise(root) {
        return git(root, &["push", "--quiet"]).map(|_| ());
    }
    let remote = push_remote(root);
    git(root, &["push", "--quiet", "-u", &remote, "HEAD"]).map(|_| ())
}

/// One Git setting, when it is set.
fn setting(root: &Path, key: &str) -> Option<String> {
    git(root, &["config", "--get", key])
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The branch checked out, unless HEAD is detached.
fn current(root: &Path) -> Option<String> {
    git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// Whether a plain `git push` would be refused because the branch's
/// upstream is a branch of another name (Git's default, `simple`, only
/// pushes to a branch of the same name).
fn upstream_named_otherwise(root: &Path) -> bool {
    if setting(root, "push.default").is_some_and(|mode| mode != "simple") {
        return false;
    }
    let Some(branch) = current(root) else {
        return false;
    };
    // Pushing goes somewhere else than pulling comes from: Git pushes the
    // branch there under its own name, whatever the upstream is called.
    let pulls_from = setting(root, &format!("branch.{branch}.remote"));
    let pushes_to = setting(root, &format!("branch.{branch}.pushRemote"))
        .or_else(|| setting(root, "remote.pushDefault"));
    if pushes_to.is_some() && pushes_to != pulls_from {
        return false;
    }
    setting(root, &format!("branch.{branch}.merge"))
        .is_some_and(|merge| merge != format!("refs/heads/{branch}"))
}

/// The remote a branch with no upstream of its own name is pushed to: the
/// one it is set to push to, the one it pulls from, `origin`, else the
/// only one there is.
fn push_remote(root: &Path) -> String {
    let remotes: Vec<String> = git(root, &["remote"])
        .map(|out| out.lines().map(str::to_string).collect())
        .unwrap_or_default();
    let known = |name: &String| remotes.contains(name);
    let branch = current(root);
    let of_branch = |key: &str| {
        branch
            .as_ref()
            .and_then(|branch| setting(root, &format!("branch.{branch}.{key}")))
    };
    of_branch("pushRemote")
        .filter(known)
        .or_else(|| setting(root, "remote.pushDefault").filter(known))
        .or_else(|| of_branch("remote").filter(known))
        .or_else(|| remotes.iter().find(|name| *name == "origin").cloned())
        .or_else(|| remotes.first().cloned())
        .unwrap_or_else(|| "origin".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_repo;

    #[test]
    fn create_switch_and_delete() {
        let root = temp_repo("branches");
        create(&root, "feature/x", None).unwrap();
        let list = branches(&root).unwrap();
        let current: Vec<_> = list
            .iter()
            .filter(|b| b.current)
            .map(|b| b.name.as_str())
            .collect();
        assert_eq!(current, ["feature/x"]);
        assert!(
            list.iter()
                .any(|b| b.name == "main" && !b.remote && b.subject == "init")
        );
        switch(&root, "main", false).unwrap();
        delete(&root, "feature/x", false).unwrap();
        assert_eq!(branches(&root).unwrap().len(), 1);
        assert!(create(&root, "-bad", None).is_err());
        assert!(create(&root, "bad..name", None).is_err());
    }

    /// A branch tracking `origin/main` (as Git sets one made from it) is
    /// pushed under its own name and tracks that; one made here from a
    /// remote branch tracks nothing until its first push.
    #[test]
    fn a_branch_made_from_the_remotes_main_is_pushed_under_its_own_name() {
        let root = temp_repo("push-upstream");
        let remote = root.with_extension("remote.git");
        let _ = std::fs::remove_dir_all(&remote);
        git(&root, &["init", "-q", "--bare", &remote.to_string_lossy()]).unwrap();
        git(
            &root,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        )
        .unwrap();
        push(&root, false).unwrap();
        // What `git switch -c topic origin/main` leaves behind.
        git(
            &root,
            &["switch", "-q", "--track", "-c", "topic", "origin/main"],
        )
        .unwrap();
        assert!(upstream_named_otherwise(&root));
        std::fs::write(root.join("x.txt"), "x").unwrap();
        git(&root, &["add", "x.txt"]).unwrap();
        git(&root, &["commit", "-q", "-m", "x"]).unwrap();
        push(&root, true).unwrap();
        let upstream = |root: &Path| {
            git(root, &["rev-parse", "--abbrev-ref", "@{upstream}"])
                .map(|out| out.trim().to_string())
                .ok()
        };
        assert_eq!(upstream(&root).as_deref(), Some("origin/topic"));
        assert!(!upstream_named_otherwise(&root));
        // The remote's main was left alone.
        let tip = |name: &str| git(&root, &["rev-parse", name]).unwrap();
        assert_ne!(tip("origin/main"), tip("origin/topic"));
        push(&root, true).unwrap();

        create(&root, "next", Some("origin/main")).unwrap();
        assert_eq!(upstream(&root), None);
        push(&root, false).unwrap();
        assert_eq!(upstream(&root).as_deref(), Some("origin/next"));
    }

    #[test]
    fn rename_merge_and_what_deleting_would_lose() {
        let root = temp_repo("branches-more");
        create(&root, "feature/x", Some("main")).unwrap();
        std::fs::write(root.join("x.txt"), "x").unwrap();
        git(&root, &["add", "x.txt"]).unwrap();
        git(&root, &["commit", "-q", "-m", "add x"]).unwrap();
        switch(&root, "main", false).unwrap();
        // Its commit is on it alone: deleting it would lose the commit.
        assert!(!is_merged(&root, "feature/x"));
        assert!(delete(&root, "feature/x", false).is_err());

        rename(&root, "feature/x", "feature/y").unwrap();
        assert!(rename(&root, "feature/y", "bad..name").is_err());
        let names: Vec<String> = branches(&root)
            .unwrap()
            .into_iter()
            .map(|b| b.name)
            .collect();
        assert!(
            names.contains(&"feature/y".to_string()) && !names.contains(&"feature/x".to_string())
        );

        merge(&root, "feature/y").unwrap();
        assert!(root.join("x.txt").exists());
        assert!(is_merged(&root, "feature/y"));
        delete(&root, "feature/y", false).unwrap();
    }

    #[test]
    fn a_tracking_note_is_counted() {
        assert_eq!(count("[ahead 2, behind 13]", "ahead "), 2);
        assert_eq!(count("[ahead 2, behind 13]", "behind "), 13);
        assert_eq!(count("[gone]", "ahead "), 0);
        assert_eq!(count("", "behind "), 0);
    }
}

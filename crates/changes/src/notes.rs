//! Review notes on changed lines: written on the diff in the Git tab, then
//! sent to a chat together, each anchored to its file and line, so the agent
//! gets one list of fixes instead of a message per remark.

use std::path::Path;

/// A note on one line of a changed file.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// Project-relative path.
    pub path: String,
    /// 1-based line in the file as it is now.
    pub line: u32,
    /// The line's text (with its `+`/` ` mark), for context.
    pub code: String,
    pub text: String,
    /// Written by an agent's review of the changes (replaced by its next).
    pub from_review: bool,
    /// On a line the changes removed: `line` is its number in the file as
    /// it was.
    pub removed: bool,
}

/// One finding of an agent's review of the changes, as the Git tab reads
/// it in full (its note on the line is the short of it).
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewFinding {
    /// `F1`, `F2`…: its name, kept from one review of the changes to the
    /// next.
    pub label: String,
    /// `critical`, `major`, `minor` or `nit`.
    pub severity: String,
    pub title: String,
    /// Project-relative path and 1-based line (none: about the changes as
    /// a whole).
    pub path: String,
    pub line: Option<u32>,
    /// What happens, why it matters, an example: Markdown.
    pub body: String,
    /// How to fix it: Markdown, with the replacement code when there is.
    pub fix: String,
}

/// The findings as one message for the agent: each in full, so it fixes
/// what was found and not what a one-line note leaves it to guess.
pub fn findings_prompt(findings: &[ReviewFinding], root: &Path) -> String {
    let mut text = format!(
        "A review of the uncommitted changes in {} found the following. Fix each one, then say what you changed:\n",
        root.display()
    );
    for finding in findings {
        text.push_str(&format!(
            "\n## {} [{}] {}\n",
            finding.label,
            finding.severity,
            finding.title.trim()
        ));
        if !finding.path.is_empty() {
            text.push_str(&match finding.line {
                Some(line) => format!("At {}:{line}\n", finding.path),
                None => format!("In {}\n", finding.path),
            });
        }
        if !finding.body.trim().is_empty() {
            text.push_str(&format!("\n{}\n", finding.body.trim()));
        }
        if !finding.fix.trim().is_empty() {
            text.push_str(&format!("\nFix: {}\n", finding.fix.trim()));
        }
    }
    text
}

/// The new-file line number of each line of a hunk (`None` for removed
/// lines), from its `@@ -a,b +c,d @@` header.
pub fn new_line_numbers(header: &str, lines: &[String]) -> Vec<Option<u32>> {
    let start = header
        .split_whitespace()
        .find_map(|part| part.strip_prefix('+'))
        .and_then(|range| range.split(',').next())
        .and_then(|first| first.parse::<u32>().ok())
        .unwrap_or(1);
    let mut next = start;
    lines
        .iter()
        .map(|line| {
            if line.starts_with('-') {
                None
            } else {
                let number = next;
                next += 1;
                Some(number)
            }
        })
        .collect()
}

/// The notes as one message for the agent.
pub fn prompt(notes: &[Note], root: &Path) -> String {
    let mut text = format!(
        "Review notes on the uncommitted changes in {}. Address each one, then say what you changed:\n",
        root.display()
    );
    for (ix, note) in notes.iter().enumerate() {
        text.push_str(&format!(
            "\n{}. {}:{}{}\n   `{}`\n   {}\n",
            ix + 1,
            note.path,
            note.line,
            // Its number is the old file's: the line is gone from the new.
            if note.removed {
                " (a removed line)"
            } else {
                ""
            },
            note.code.trim_end(),
            note.text.trim()
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_lines_on_the_new_side() {
        let lines: Vec<String> = [" a", "-b", "+c", "+d", " e"]
            .iter()
            .map(|line| line.to_string())
            .collect();
        assert_eq!(
            new_line_numbers("@@ -10,4 +12,5 @@ fn main()", &lines),
            vec![Some(12), None, Some(13), Some(14), Some(15)]
        );
    }

    #[test]
    fn anchors_each_note() {
        let notes = vec![Note {
            path: "src/app.rs".into(),
            line: 7,
            code: "+    let x = 1;".into(),
            text: "Name this better".into(),
            from_review: false,
            removed: false,
        }];
        let text = prompt(&notes, Path::new("/repo"));
        assert!(text.contains("1. src/app.rs:7"));
        assert!(text.contains("Name this better"));
    }
}

//! A Markdown document as its blocks: headings, paragraphs, list items,
//! to-dos, quotes, code, dividers, and anything else (tables, HTML, front
//! matter) as it is written.
//!
//! The rendered view of a long document shows it a block at a time (see
//! [`crate::markdown`]), and the editor goes on with a list when Enter is
//! pressed in one ([`continue_list`]). Each block keeps the exact text it
//! was read from, and the whitespace after it.

use markdown::mdast::Node;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Kind {
    Paragraph,
    Heading(u8),
    Bullet {
        indent: String,
        marker: char,
    },
    Numbered {
        indent: String,
        number: u64,
        delimiter: char,
    },
    Todo {
        indent: String,
        marker: char,
        checked: bool,
    },
    Quote,
    Code {
        fence: String,
        lang: String,
    },
    Divider,
    /// Kept as Markdown: tables, HTML, front matter, footnotes…
    Raw,
}

impl Kind {
    pub fn is_list(&self) -> bool {
        matches!(
            self,
            Kind::Bullet { .. } | Kind::Numbered { .. } | Kind::Todo { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: Kind,
    /// The text without its Markdown marks (`# `, `- [ ] `, `> `, fences).
    pub body: String,
    /// The block as it is written.
    pub source: String,
    /// The whitespace after the block, up to the next one.
    pub gap: String,
}

/// A document: what comes before the first block, and the blocks.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document {
    pub leading: String,
    pub blocks: Vec<Block>,
}

impl Document {
    pub fn parse(text: &str) -> Self {
        // Nested too deeply to parse (it would freeze the app, then
        // overflow the stack): one block, kept as it is.
        if ph_ui::markdown::nests_too_deep(text) {
            return Self::raw(text);
        }
        let mut options = markdown::ParseOptions::gfm();
        options.constructs.frontmatter = true;
        // The parser panics on a few texts (`---`, a blank line and a list
        // marker, as when a list is typed under a rule at the top of a
        // file): such a text is one block too.
        let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            markdown::to_mdast(text, &options)
        }));
        let Ok(Ok(root)) = parsed else {
            return Self::raw(text);
        };
        let Some(children) = root.children() else {
            return Self::raw(text);
        };
        // Where each top-level block (or list item) starts and ends.
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for child in children {
            match child {
                Node::List(list) => {
                    for item in &list.children {
                        if let Some(position) = item.position() {
                            spans.push((position.start.offset, position.end.offset));
                        }
                    }
                }
                other => {
                    if let Some(position) = other.position() {
                        spans.push((position.start.offset, position.end.offset));
                    }
                }
            }
        }
        // A block's trailing line breaks belong to the gap after it.
        for (start, end) in &mut spans {
            *end = *start + text[*start..*end].trim_end_matches(['\n', '\r']).len();
        }
        if spans.is_empty() {
            return Self {
                leading: text.to_string(),
                blocks: Vec::new(),
            };
        }
        let leading = text[..spans[0].0].to_string();
        let blocks = spans
            .iter()
            .enumerate()
            .map(|(ix, &(start, end))| {
                let next = spans.get(ix + 1).map(|span| span.0).unwrap_or(text.len());
                let source = &text[start..end];
                let (kind, body) = classify(source);
                Block {
                    kind,
                    body,
                    source: source.to_string(),
                    gap: text[end..next.max(end)].to_string(),
                }
            })
            .collect();
        Self { leading, blocks }
    }

    fn raw(text: &str) -> Self {
        Self {
            leading: String::new(),
            blocks: vec![Block {
                kind: Kind::Raw,
                body: text.to_string(),
                source: text.to_string(),
                gap: String::new(),
            }],
        }
    }

    /// The document as it was read.
    pub fn text(&self) -> String {
        let mut out = self.leading.clone();
        for block in &self.blocks {
            out.push_str(&block.source);
            out.push_str(&block.gap);
        }
        out
    }
}

/// What a block's text is, and its body without the marks.
pub fn classify(source: &str) -> (Kind, String) {
    let trimmed = source.trim_start();
    // Fenced code.
    for fence in ["```", "~~~"] {
        if trimmed.starts_with(fence) && source.trim_end().len() > 3 {
            let (first, rest) = source.split_once('\n').unwrap_or((source, ""));
            let marks = first.trim_start();
            let fence_len = marks
                .chars()
                .take_while(|c| *c == fence.as_bytes()[0] as char)
                .count();
            let fence_text: String = marks.chars().take(fence_len).collect();
            let lang = marks[fence_len..].trim().to_string();
            let body = rest
                .strip_suffix(fence_text.as_str())
                .or_else(|| rest.trim_end().strip_suffix(fence_text.as_str()))
                .unwrap_or(rest);
            let body = body.strip_suffix('\n').unwrap_or(body);
            return (
                Kind::Code {
                    fence: fence_text,
                    lang,
                },
                body.to_string(),
            );
        }
    }
    // ATX headings.
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes)
        && !source.contains('\n')
        && trimmed[hashes..].starts_with([' ', '\t'])
    {
        let body = heading_text(&trimmed[hashes..]);
        return (Kind::Heading(hashes as u8), body.to_string());
    }
    if matches!(
        trimmed.trim_end(),
        "---" | "***" | "___" | "- - -" | "* * *"
    ) {
        return (Kind::Divider, String::new());
    }
    if trimmed.starts_with('>') {
        let body = source
            .lines()
            .map(|line| {
                let line = line.trim_start();
                let line = line.strip_prefix('>').unwrap_or(line);
                line.strip_prefix(' ').unwrap_or(line)
            })
            .collect::<Vec<_>>()
            .join("\n");
        return (Kind::Quote, body);
    }
    if let Some((kind, body)) = list_item(source) {
        return (kind, body);
    }
    if trimmed.starts_with('|') || trimmed.starts_with('<') || source.starts_with("---\n") {
        return (Kind::Raw, source.to_string());
    }
    // Setext headings and other forms stay Markdown.
    if source.lines().count() == 2
        && source.lines().nth(1).is_some_and(|line| {
            !line.trim().is_empty() && line.trim().chars().all(|c| c == '=' || c == '-')
        })
    {
        return (Kind::Raw, source.to_string());
    }
    (Kind::Paragraph, source.to_string())
}

/// A heading's text, without a closing run of `#`. Such a run closes the
/// heading only after a space (`# Title ##`): in `# C#` the `#` is part of
/// the title, and so is an escaped one (`\#`).
fn heading_text(content: &str) -> &str {
    let content = content.trim();
    let text = content.trim_end_matches('#');
    if text.is_empty() || text.ends_with([' ', '\t']) {
        text.trim_end()
    } else {
        content
    }
}

/// A list item: its marker and the rest.
fn list_item(source: &str) -> Option<(Kind, String)> {
    let indent_len = source.len() - source.trim_start_matches([' ', '\t']).len();
    let indent = source[..indent_len].to_string();
    let rest = &source[indent_len..];
    let first = rest.chars().next()?;
    let (marker_kind, after) = if matches!(first, '-' | '*' | '+') {
        (None, &rest[1..])
    } else {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        let delimiter = rest[digits..].chars().next()?;
        if !matches!(delimiter, '.' | ')') {
            return None;
        }
        (
            Some((rest[..digits].parse::<u64>().ok()?, delimiter)),
            &rest[digits + 1..],
        )
    };
    if !(after.is_empty() || after.starts_with([' ', '\t', '\n'])) {
        return None;
    }
    let after = after.strip_prefix(' ').unwrap_or(after);
    if marker_kind.is_none() {
        for (open, checked) in [("[ ] ", false), ("[x] ", true), ("[X] ", true)] {
            if let Some(body) = after.strip_prefix(open) {
                return Some((
                    Kind::Todo {
                        indent,
                        marker: first,
                        checked,
                    },
                    body.to_string(),
                ));
            }
        }
        if matches!(after, "[ ]" | "[x]" | "[X]") {
            return Some((
                Kind::Todo {
                    indent,
                    marker: first,
                    checked: after != "[ ]",
                },
                String::new(),
            ));
        }
        return Some((
            Kind::Bullet {
                indent,
                marker: first,
            },
            after.to_string(),
        ));
    }
    let (number, delimiter) = marker_kind?;
    Some((
        Kind::Numbered {
            indent,
            number,
            delimiter,
        },
        after.to_string(),
    ))
}

/// What Enter does at the end of `line` in Markdown source.
#[derive(Debug, Clone, PartialEq)]
pub enum Continue {
    /// Start the next item with this text (`- `, `3. `, `- [ ] `).
    Item(String),
    /// The item is empty: end the list (take the marker away).
    End,
}

/// Whether `line` (up to the cursor) is a list item, and how Enter goes on.
pub fn continue_list(line: &str) -> Option<Continue> {
    let (kind, body) = list_item(line)?;
    if body.trim().is_empty() {
        return Some(Continue::End);
    }
    Some(Continue::Item(match kind {
        Kind::Bullet { indent, marker } => format!("{indent}{marker} "),
        Kind::Todo { indent, marker, .. } => format!("{indent}{marker} [ ] "),
        Kind::Numbered {
            indent,
            number,
            delimiter,
        } => format!("{indent}{}{delimiter} ", number + 1),
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "---\ntitle: x\n---\n\n# Title\n\nSome *text*\non two lines.\n\n- [x] done\n- [ ] todo\n  - nested\n\n1. one\n2. two\n\n> quote\n> more\n\n```rust\nfn main() {}\n```\n\n| a | b |\n| - | - |\n| 1 | 2 |\n\n***\n\nSetext\n======\n";

    #[test]
    fn round_trips_exactly() {
        let document = Document::parse(SAMPLE);
        assert_eq!(document.text(), SAMPLE);
        let kinds: Vec<&Kind> = document.blocks.iter().map(|block| &block.kind).collect();
        assert!(matches!(kinds[0], Kind::Raw));
        assert!(matches!(kinds[1], Kind::Heading(1)));
        assert!(matches!(kinds[2], Kind::Paragraph));
        assert!(matches!(kinds[3], Kind::Todo { checked: true, .. }));
        assert!(matches!(kinds[4], Kind::Todo { checked: false, .. }));
        assert!(matches!(kinds[5], Kind::Numbered { number: 1, .. }));
        assert!(matches!(kinds[7], Kind::Quote));
        assert!(matches!(kinds[8], Kind::Code { lang, .. } if lang == "rust"));
        assert!(matches!(kinds[9], Kind::Raw));
        assert!(matches!(kinds[10], Kind::Divider));
        assert_eq!(document.blocks[4].body, "todo\n  - nested");
        assert_eq!(document.blocks[7].body, "quote\nmore");
        assert_eq!(document.blocks[8].body, "fn main() {}");
    }

    #[test]
    fn a_heading_keeps_the_hash_of_its_last_word() {
        let heading = |source: &str| match classify(source) {
            (Kind::Heading(level), body) => (level, body),
            other => panic!("a heading: {other:?}"),
        };
        assert_eq!(
            heading("## Building with C#"),
            (2, "Building with C#".into())
        );
        assert_eq!(heading("# F#"), (1, "F#".into()));
        assert_eq!(heading("# Title ##"), (1, "Title".into()));
        assert_eq!(heading("# Title #  "), (1, "Title".into()));
        assert_eq!(heading("# An escaped \\#"), (1, "An escaped \\#".into()));
        assert_eq!(heading("### ###"), (3, String::new()));
    }

    #[test]
    fn text_the_parser_cannot_take_is_one_block() {
        // Deep enough to freeze the parser and overflow the stack.
        for deep in [">".repeat(5000), "- ".repeat(5000)] {
            let document = Document::parse(&deep);
            assert_eq!(document.blocks.len(), 1);
            assert_eq!(document.blocks[0].kind, Kind::Raw);
            assert_eq!(document.text(), deep);
        }
        // The parser panics on these.
        for text in ["---\n\n- ", "---\n\n>", "---\n\n1. "] {
            let document = Document::parse(text);
            assert_eq!(document.text(), text);
        }
    }

    #[test]
    fn enter_goes_on_with_a_list() {
        assert_eq!(
            continue_list("  - item"),
            Some(Continue::Item("  - ".into()))
        );
        assert_eq!(
            continue_list("9. ninth"),
            Some(Continue::Item("10. ".into()))
        );
        assert_eq!(
            continue_list("* [x] done"),
            Some(Continue::Item("* [ ] ".into()))
        );
        assert_eq!(continue_list("- "), Some(Continue::End));
        assert_eq!(continue_list("plain"), None);
    }
}

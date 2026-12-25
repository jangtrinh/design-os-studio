//! Every `designos` / `designos-studio` command the docs and the agent skill show goes through the real parser, so a page
//! cannot teach a flag, a tab or a panel the app refuses.

use super::parse;
use std::path::Path;

const DOCS: [&str; 6] = ["skills/design-os-studio/SKILL.md", "docs/cookbook.md", "docs/llms-full.txt", "docs/install.md", "docs/index.html", "README.md"];
/// Pages that list flags on their own (`--panel <specs\|cmdk>`), not only inside whole commands.
const FLAG_LISTS: [&str; 2] = ["skills/design-os-studio/SKILL.md", "docs/cookbook.md"];
const BINARIES: [&str; 2] = ["designos-studio", "designos"];

/// Splits a command the way a shell does, as far as the docs need it: quotes group words and `#` starts a comment.
fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut word, mut quote, mut started) = (String::new(), None, false);
    for c in command.chars() {
        match c {
            c if quote == Some(c) => quote = None,
            '"' | '\'' if quote.is_none() => (quote, started) = (Some(c), true),
            '#' if quote.is_none() && !started => break,
            c if c.is_whitespace() && quote.is_none() => {
                if started {
                    words.push(std::mem::take(&mut word));
                }
                started = false;
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// The commands on `line`: a whole line in a code block, or a span in backticks or `<code>`.
fn commands(line: &str) -> Vec<&str> {
    let spans = line.split('`').flat_map(|part| part.split("<code>")).map(|part| part.split("</code>").next().unwrap_or(part));
    spans.map(str::trim).filter(|span| BINARIES.iter().any(|b| span.strip_prefix(b).is_some_and(|rest| rest.starts_with(' ')))).collect()
}

/// The spans of `line` that name flags without a command: `` `--tab <design\|prototype>` `` or `(--panel specs)`.
fn flag_lists(line: &str) -> Vec<&str> {
    if ["| `designos-mcp`", "| `designos-diff`"].iter().any(|row| line.starts_with(row)) || line.contains("cargo ") {
        return Vec::new();
    }
    let in_backticks = line.split('`').skip(1).step_by(2);
    let in_parentheses = line.split('(').skip(1).filter_map(|part| part.split(')').next());
    in_backticks.chain(in_parentheses).filter(|span| span.trim_start_matches('[').starts_with("--")).collect()
}

/// Every flag in `text` with the value after it, one entry per value offered. A placeholder such as `<WxH>` is no value.
/// Each flag stands alone, so nothing earlier in a command can hide it from the parser.
fn flags(text: &str) -> Vec<Vec<String>> {
    let words: Vec<String> = words(text).iter().map(|w| w.trim_matches(['[', ']']).to_string()).collect();
    let mut flags = Vec::new();
    for (i, flag) in words.iter().enumerate().filter(|(_, w)| w.starts_with("--")) {
        let value = words.get(i + 1).filter(|v| !v.starts_with("--")).map(String::as_str).unwrap_or_default();
        let offered = value.strip_prefix('<').and_then(|v| v.strip_suffix('>'));
        match offered {
            Some(list) if list.contains('|') => flags.extend(list.split('|').map(|v| vec![flag.clone(), v.trim_end_matches('\\').to_string()])),
            Some(_) => flags.push(vec![flag.clone()]),
            None if value.is_empty() => flags.push(vec![flag.clone()]),
            None => flags.push(vec![flag.clone(), value.to_string()]),
        }
    }
    flags
}

/// Why the parser refuses `args`. A missing value does not count: a page may name a flag without one.
fn refusal(args: Vec<String>) -> Option<String> {
    parse(args).err().filter(|e| ["unknown ", "invalid "].iter().any(|kind| e.starts_with(kind)))
}

#[test]
fn the_docs_show_only_flags_and_values_the_command_line_takes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let (mut refused, mut checked) = (Vec::new(), 0);
    for doc in DOCS {
        let text = std::fs::read_to_string(root.join(doc)).unwrap_or_else(|e| panic!("{doc}: {e}"));
        for (i, line) in text.lines().enumerate() {
            let mut shown = commands(line);
            if FLAG_LISTS.contains(&doc) {
                shown.extend(flag_lists(line));
            }
            for args in shown.into_iter().flat_map(flags) {
                checked += 1;
                let shown = args.join(" ");
                refused.extend(refusal(args).map(|e| format!("{doc}:{}: `{shown}`: {}", i + 1, e.split(" (").next().unwrap_or(&e))));
            }
        }
    }
    assert!(checked > 100, "the docs show flags, but only {checked} were found: the reader above no longer matches the pages");
    assert!(refused.is_empty(), "the app refuses what these pages show:\n{}", refused.join("\n"));
}

#[test]
fn the_reader_of_the_docs_sees_every_flag_and_every_value_offered() {
    let refused = |text: &str| flags(text).into_iter().filter_map(refusal).count();
    assert_eq!(commands("Run `designos a.fig --bogus` or `designos-mcp --workspace .`."), ["designos a.fig --bogus"]);
    assert_eq!(words(r#"designos "a b.fig" --select 'Card "B"' # why"#), ["designos", "a b.fig", "--select", "Card \"B\""]);
    assert_eq!(flag_lists(r"| `designos-studio` | `--tab <design\|dev>` | `[--gpu]` | (--panel specs) |").len(), 3);
    assert_eq!(refused(r"--tab <design\|dev> --panel <specs\|nowhere>"), 2);
    assert_eq!(refused("designos a.fig --size <WxH> --select 'Card B' --codegen <language> --bogus <x> [--nope]"), 2, "a placeholder hides nothing after it");
    assert_eq!(refused("designos a.fig --size big --zoom 0"), 2);
    assert_eq!(refused("designos a.fig --size <WxH> --panel specs --dev react --screenshot out.png"), 0);
}

//! What a question would name in code: a code passage's path words, its symbols (split at case and
//! underscores), its comments and docstrings, and a short description of its file (the header
//! comment or docstring, which carries the usage line). Built at the checkpoint beside each code
//! passage so a question that shares no wording with the code still reaches it by these names.
use crate::types::Language;

/// Characters of a file's header kept as its description (today's setting).
const DESCRIPTION_CHARS: usize = 400;
/// Lines read from the top of a file for its description and interpreter line (today's setting).
const HEADER_LINES: usize = 16;

/// The searchable names of one code passage, one field each, so a ranker can weigh them apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeTerms {
    /// The file's path words and its description.
    pub head: String,
    /// Declared names: functions, types, constants, variables and command-line options.
    pub symbols: String,
    /// Comments and docstrings.
    pub prose: String,
    /// Every identifier of the code itself, split into words.
    pub body: String,
}

impl CodeTerms {
    /// All fields as one text, as a subject's coverage reads it.
    pub fn text(&self) -> String {
        [&self.head, &self.symbols, &self.prose, &self.body]
            .iter()
            .filter(|f| !f.is_empty())
            .map(|f| f.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Words of an identifier or path: `BUILD_SLOTS` gives build, slots; `CallerIdentity` gives
/// caller, identity; `build-slot.sh` gives build, slot, sh. Single letters are dropped.
pub fn identifier_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        let chars: Vec<char> = token.chars().collect();
        let mut start = 0;
        for i in 1..=chars.len() {
            let boundary = i == chars.len() || {
                let (prev, here) = (chars[i - 1], chars[i]);
                let next_lower = chars.get(i + 1).is_some_and(|c| c.is_ascii_lowercase());
                (prev.is_ascii_lowercase() && here.is_ascii_uppercase())
                    || (prev.is_ascii_uppercase() && here.is_ascii_uppercase() && next_lower)
                    || (prev.is_ascii_alphabetic() != here.is_ascii_alphabetic())
            };
            if boundary {
                if i - start > 1 {
                    out.push(chars[start..i].iter().collect::<String>().to_lowercase());
                }
                start = i;
            }
        }
    }
    out
}

/// The comment text of a line, without its marker; None for a line of code. An interpreter line
/// and an encoding line are no comments.
fn comment(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with("# -*-") {
        return None;
    }
    // A shell or Python comment is `#` then a space (or nothing): `#!`, `#[` and `#include` are not.
    if let Some(rest) = t.strip_prefix('#') {
        return (rest.is_empty() || rest.starts_with([' ', '\t', '#']))
            .then(|| rest.trim_start_matches('#').trim());
    }
    for marker in ["///", "//!", "//", "/*", "*/", "* "] {
        if let Some(rest) = t.strip_prefix(marker) {
            return Some(rest.trim_start_matches(['/', '!', '*']).trim());
        }
    }
    (t == "*").then_some("")
}

fn docstring_quote(line: &str) -> Option<&'static str> {
    let t = line.trim_start();
    ["\"\"\"", "'''"].into_iter().find(|q| t.starts_with(q))
}

/// A file's description: its first comment block or docstring (after the interpreter line),
/// which by the house's habit says what the file is and how it is called.
pub fn describe(content: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_doc: Option<&str> = None;
    for line in content.lines().take(HEADER_LINES) {
        if let Some(quote) = in_doc {
            let text = line.trim();
            if let Some(end) = text.find(quote) {
                out.push(text[..end].to_owned());
                break;
            }
            out.push(text.to_owned());
        } else if let Some(quote) = docstring_quote(line) {
            let rest = line.trim_start()[quote.len()..].trim();
            if let Some(end) = rest.find(quote) {
                out.push(rest[..end].to_owned());
                break;
            }
            out.push(rest.to_owned());
            in_doc = Some(quote);
        } else if let Some(text) = comment(line) {
            if !text.is_empty() || !out.is_empty() {
                out.push(text.to_owned());
            }
        } else if line.trim_start().starts_with("#!") || line.trim().is_empty() {
            if !out.is_empty() && line.trim().is_empty() {
                break;
            }
        } else if !out.is_empty() {
            break;
        }
        if out.iter().map(String::len).sum::<usize>() >= DESCRIPTION_CHARS {
            break;
        }
    }
    let joined = out
        .into_iter()
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    clip(&joined, DESCRIPTION_CHARS)
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => text[..at].to_owned(),
        None => text.to_owned(),
    }
}

/// The language an interpreter line names (`#!/usr/bin/env bash`, `#!/bin/sh`).
pub fn script_language(content: &str) -> Option<Language> {
    let first = content.lines().next()?.strip_prefix("#!")?;
    let mut words = first.split_whitespace();
    let program = words.next()?.rsplit('/').next()?;
    let program = if program == "env" {
        words.find(|w| !w.starts_with('-'))?
    } else {
        program
    };
    if program.starts_with("python") {
        Some(Language::Python)
    } else if matches!(program, "sh" | "bash" | "dash" | "zsh" | "ksh") {
        Some(Language::Shell)
    } else {
        Some(Language::Other(program.to_owned()))
    }
}

/// A first-party script, as the house writes one: an interpreter line, then a header that says
/// what it is. A bare wrapper with no header, and a file its header calls generated or installed
/// by another tool, carry nothing a question would name and stay out.
pub fn is_described_script(head: &str) -> bool {
    if script_language(head).is_none() {
        return false;
    }
    let description = describe(head);
    let lower = description.to_lowercase();
    description.split_whitespace().count() >= 3
        && ![
            "generated by",
            "written by",
            "managed by",
            "do not edit",
            "autogenerated",
            "auto-generated",
        ]
        .iter()
        .any(|m| lower.contains(m))
}

/// Names a line declares: functions, types, constants, variables and options.
fn declared(line: &str, out: &mut Vec<String>) {
    const KEYWORDS: &[&str] = &[
        "fn", "def", "class", "struct", "enum", "const", "static", "let", "type", "trait", "mod",
        "function", "local", "export", "readonly", "impl", "var",
    ];
    let words: Vec<&str> = line
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    for pair in words.windows(2) {
        if KEYWORDS.contains(&pair[0]) && pair[1] != "mut" {
            out.push(pair[1].to_owned());
        }
    }
    let t = line.trim_start();
    // Shell: `NAME=value`, `name() {`, `$NAME` and `${NAME:-x}`; any language: `--option`.
    if let Some((name, _)) = t.split_once('=') {
        let name = name.trim_end();
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            out.push(name.to_owned());
        }
    }
    if let Some(name) = t.strip_suffix("() {").or_else(|| t.strip_suffix("(){")) {
        if name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            out.push(name.to_owned());
        }
    }
    let bytes = line.as_bytes();
    for (i, _) in line.match_indices('$') {
        let rest = &line[i + 1..];
        let rest = rest.strip_prefix('{').unwrap_or(rest);
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if name.len() > 1 && name.chars().next().is_some_and(|c| !c.is_ascii_digit()) {
            out.push(name);
        }
    }
    for (i, _) in line.match_indices("--") {
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        let name: String = line[i + 2..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        if name.len() > 1 && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            out.push(name);
        }
    }
}

/// The searchable names of one code passage of `path`, whose file is described by `description`.
pub fn derive(path: &str, content: &str, description: &str) -> CodeTerms {
    let mut prose = Vec::new();
    let mut symbols = Vec::new();
    let mut body = Vec::new();
    let mut in_doc: Option<&str> = None;
    for line in content.lines() {
        if let Some(quote) = in_doc {
            match line.find(quote) {
                Some(end) => {
                    prose.push(line[..end].trim().to_owned());
                    in_doc = None;
                }
                None => prose.push(line.trim().to_owned()),
            }
            continue;
        }
        if let Some(quote) = docstring_quote(line) {
            let rest = &line.trim_start()[quote.len()..];
            match rest.find(quote) {
                Some(end) => prose.push(rest[..end].trim().to_owned()),
                None => {
                    prose.push(rest.trim().to_owned());
                    in_doc = Some(quote);
                }
            }
            continue;
        }
        if let Some(text) = comment(line) {
            prose.push(text.to_owned());
            continue;
        }
        declared(line, &mut symbols);
        body.extend(identifier_words(line));
    }
    let mut head = identifier_words(path);
    if !description.is_empty() {
        head.push(description.to_owned());
    }
    symbols.sort();
    symbols.dedup();
    CodeTerms {
        head: head.join(" "),
        symbols: identifier_words(&symbols.join(" ")).join(" "),
        prose: prose
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        body: body.join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_split_at_case_underscores_and_digits() {
        assert_eq!(identifier_words("BUILD_SLOTS"), ["build", "slots"]);
        assert_eq!(
            identifier_words("CallerIdentity::Own"),
            ["caller", "identity", "own"]
        );
        assert_eq!(identifier_words("HTTPServer2go"), ["http", "server", "go"]);
        assert_eq!(
            identifier_words(".local/bin/build-slot"),
            ["local", "bin", "build", "slot"]
        );
    }

    #[test]
    fn a_shell_script_gives_its_header_symbols_and_options() {
        let script = "#!/usr/bin/env bash\n# build-slot CMD... — runs a heavy build in a shared slot,\n# at most BUILD_SLOTS at once.\nn=${BUILD_SLOTS:-2}; d=/tmp/slots\ntemp() {\n  sensors --json\n}\n";
        let description = describe(script);
        assert!(description.starts_with("build-slot CMD"));
        assert!(description.contains("at once"));
        let terms = derive(".local/bin/build-slot", script, &description);
        assert!(terms
            .head
            .starts_with("local bin build slot build-slot CMD"));
        for word in ["build", "slots", "temp", "json"] {
            assert!(
                terms.symbols.split(' ').any(|w| w == word),
                "{word} in {:?}",
                terms.symbols
            );
        }
        assert!(terms.prose.contains("shared slot"));
        assert!(terms.body.contains("sensors"));
    }

    #[test]
    fn a_python_docstring_is_the_description() {
        let script = "#!/usr/bin/env python3\n\"\"\"Outcome check for a campaign root, run before every deploy.\n\nusage: outcome_check.py ROOT\n\"\"\"\nimport sys\ndef check_outcome(root):\n    return root\n";
        // The whole docstring, its usage line included.
        assert_eq!(
            describe(script),
            "Outcome check for a campaign root, run before every deploy. usage: outcome_check.py ROOT"
        );
        let terms = derive("skills/scripts/outcome_check.py", script, &describe(script));
        assert!(terms.symbols.contains("check outcome"));
        assert!(terms.prose.contains("usage: outcome_check.py ROOT"));
    }

    #[test]
    fn rust_doc_comments_and_declarations_are_read() {
        let code = "/// Whether a caller is his own seat.\npub fn identity_for(caller: &Caller) -> CallerIdentity {\n    let machine_seat = caller.machine_seat;\n}\n";
        let terms = derive("src/source_readers.rs", code, "");
        assert!(terms.prose.contains("his own seat"));
        assert!(terms.symbols.contains("identity for"));
        assert!(terms.symbols.contains("machine seat"));
        assert!(terms.head.contains("source readers"));
    }

    #[test]
    fn only_described_first_party_scripts_are_admitted() {
        assert!(is_described_script(
            "#!/bin/bash\n# msg-claude — send a message to a running session\nset -eu\n"
        ));
        assert!(!is_described_script(
            "#!/bin/bash\nexport MISE_MINIMUM_RELEASE_AGE=0\nexec mise x claude\n"
        ));
        assert!(!is_described_script(
            "#!/bin/bash\n\n# Written by omarchy-install-hermes-cli.\n\nexport UV_PYTHON=3.13\n"
        ));
        assert!(!is_described_script("plain text with no interpreter\n"));
        assert_eq!(
            script_language("#!/usr/bin/env -S python3 -I\n"),
            Some(Language::Python)
        );
        assert_eq!(script_language("#!/bin/sh\n"), Some(Language::Shell));
    }
}

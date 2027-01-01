//! Raw text input blocks (`// @input: name <<'TAG'` … `TAG`), and preparing a program to run. Port of
//! `packages/core/src/codemode/input-blocks.ts` and `CodeModeTool.prepare` (2.4.5, #67579, #68369, #67627; the
//! closing line and unclosed blocks as 2.7.0 has them, #76528).

use crate::codemode::compile;
use crate::interp::errors::{format_location, Diagnostic, DiagnosticKind, Location};
use crate::number::is_js_whitespace;

/// A program with its input blocks taken out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    /// The program, each block replaced by empty lines so line numbers in errors still match the source.
    pub code: String,
    /// The blocks' text by name, in order; `None` without blocks, so a program without any sees no `inputs`.
    pub inputs: Option<Vec<(String, String)>>,
    /// A program line equal to a block's tag: if the program fails to parse, that block may have ended there early.
    pub collision: Option<Collision>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Collision {
    pub line: usize,
    pub opener: usize,
}

/// A program ready to run: its code without the blocks, which parses, and the blocks' text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub code: String,
    pub inputs: Option<Vec<(String, String)>>,
}

impl Prepared {
    /// The `inputs` binding as a JSON object, when the program has blocks.
    pub fn inputs_value(&self) -> Option<serde_json::Value> {
        self.inputs.as_ref().map(|inputs| {
            serde_json::Value::Object(inputs.iter().map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone()))).collect())
        })
    }
}

fn is_ws(c: char) -> bool {
    (c as u32) < 0x10000 && is_js_whitespace(c as u16)
}

fn trim_start(s: &str) -> &str {
    s.trim_start_matches(is_ws)
}

fn ident(s: &str) -> Option<(&str, &str)> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return None;
    }
    let end = chars.find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_' || *c == '$')).map(|(i, _)| i).unwrap_or(s.len());
    Some((&s[..end], &s[end..]))
}

/// `/^\s*\/\/\s*@input:\s*([A-Za-z_$][\w$]*)\s*<<\s*(['"]?)([A-Za-z_$][\w$]*)\2\s*$/`: lenient about spacing and the
/// tag's quotes, as shell heredocs are, since a near miss would otherwise run its text as code.
fn opener(line: &str) -> Option<(&str, &str)> {
    let rest = trim_start(line).strip_prefix("//")?;
    let rest = trim_start(rest).strip_prefix("@input:")?;
    let (name, rest) = ident(trim_start(rest))?;
    let rest = trim_start(rest).strip_prefix("<<")?;
    let rest = trim_start(rest);
    let (quote, rest) = match rest.chars().next() {
        Some(q @ ('\'' | '"')) => (Some(q), &rest[1..]),
        _ => (None, rest),
    };
    let (tag, mut rest) = ident(rest)?;
    if let Some(q) = quote {
        rest = rest.strip_prefix(q)?;
    }
    rest.chars().all(is_ws).then_some((name, tag))
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// `stripCR(line).replace(/[ \t]+$/, "")`: a closing line may end in spaces or tabs (2.7.0, #76528).
fn trim_closer(line: &str) -> &str {
    strip_cr(line).trim_end_matches([' ', '\t'])
}

/// `/^\s*\/\/\s*([A-Za-z_$][\w$]*)[ \t]*$/`: a line that is a comment holding only a tag, which a block's author may
/// have meant as its closing line.
fn commented_tag(line: &str) -> Option<&str> {
    let rest = trim_start(line).strip_prefix("//")?;
    let (tag, rest) = ident(trim_start(rest))?;
    rest.chars().all(|c| c == ' ' || c == '\t').then_some(tag)
}

fn diagnostic(line: usize, message: String) -> Diagnostic {
    let location = Location { line: line as u32, column: 1 };
    Diagnostic {
        kind: DiagnosticKind::ParseError,
        message: format!("SyntaxError: {message}{}", format_location(Some(location))),
        location: Some(location),
        suggestions: None,
    }
}

/// Where a line of the program ends (`ScanState`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scan {
    Code,
    Template,
    BlockComment,
}

/// `scanLine`: tracks multi-line template literals and block comments, so an unmatched opener inside one stays plain
/// text. It reads UTF-16 code units as upstream's loop does; every character it tests is ASCII, so reading `char`s
/// gives the same states.
fn scan_line(line: &str, initial: Scan) -> Scan {
    let chars: Vec<char> = line.chars().collect();
    let mut state = initial;
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();
        if state == Scan::BlockComment {
            if ch == '*' && next == Some('/') {
                state = Scan::Code;
                i += 1;
            }
        } else if ch == '\\' {
            i += 1;
        } else if state == Scan::Template {
            if ch == '`' {
                state = Scan::Code;
            }
        } else if let Some(open) = quote {
            if ch == open {
                quote = None;
            }
        } else if ch == '/' && next == Some('/') {
            return Scan::Code;
        } else if ch == '/' && next == Some('*') {
            state = Scan::BlockComment;
            i += 1;
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch == '`' {
            state = Scan::Template;
        }
        i += 1;
    }
    state
}

/// Removes `// @input: <name> <<'TAG'` ... `TAG` blocks from a program and returns their text by name. A block's text
/// runs up to the first line equal to its tag, ignoring trailing spaces or tabs. Blocks may stand anywhere, though the
/// description asks for them at the top of `code`. An opener without a closing line is an error, unless it stands
/// inside a multi-line template literal or block comment, where it is plain text (2.7.0, #76528; until then it was a
/// plain comment anywhere after the program's first line of code).
pub fn parse(source: &str) -> Result<Parsed, Diagnostic> {
    let lines: Vec<&str> = source.split('\n').collect();
    let mut inputs: Vec<(String, String)> = Vec::new();
    let mut openers: Vec<(&str, usize)> = Vec::new();
    let mut program: Vec<&str> = Vec::new();
    let mut state = Scan::Code;
    let mut index = 0;
    while index < lines.len() {
        let matched = opener(strip_cr(lines[index]));
        let close = matched.and_then(|(_, tag)| (index + 1..lines.len()).find(|&at| trim_closer(lines[at]) == tag));
        let (name, tag) = match (matched, close) {
            (Some(m), Some(_)) => m,
            (Some(m), None) if state == Scan::Code => m,
            _ => {
                state = scan_line(lines[index], state);
                program.push(lines[index]);
                index += 1;
                continue;
            }
        };
        if inputs.iter().any(|(n, _)| n == name) {
            return Err(diagnostic(index + 1, format!("duplicate input block name \"{name}\"")));
        }
        let Some(close) = close else {
            let commented = (index + 1..lines.len()).find(|&at| commented_tag(strip_cr(lines[at])) == Some(tag));
            let hint = commented
                .map(|at| format!(" (line {} is a comment; close with a line of just {tag}, not a comment)", at + 1))
                .unwrap_or_default();
            return Err(diagnostic(index + 1, format!("input block \"{name}\" has no closing {tag} line{hint}")));
        };
        // The last body line's \r belongs to the line break before the closing tag.
        inputs.push((name.to_string(), strip_cr(&lines[index + 1..close].join("\n")).to_string()));
        openers.push((tag, index));
        program.extend(std::iter::repeat_n("", close - index + 1));
        index = close + 1;
    }
    let collision = program.iter().enumerate().find_map(|(index, line)| {
        openers
            .iter()
            .rev()
            .find(|(tag, at)| *tag == trim_closer(line) && *at < index)
            .map(|(_, at)| Collision { line: index + 1, opener: at + 1 })
    });
    Ok(Parsed { code: program.join("\n"), inputs: (!inputs.is_empty()).then_some(inputs), collision })
}

/// A program's parse failure, with a hint when an input block may have ended early. The hint goes after the error's
/// text and before its `    at <program>:line:col` line, when it has one.
pub fn explain(parsed: &Parsed, error: Diagnostic) -> Diagnostic {
    let Some(collision) = parsed.collision.filter(|_| error.kind == DiagnosticKind::ParseError) else { return error };
    let (text, stack) = match error.message.find("\n    at ") {
        Some(at) => error.message.split_at(at),
        None => (error.message.as_str(), ""),
    };
    let message = format!(
        "{text}{} Line {line} equals the tag of the input block opened at line {opener}; if the block ended early before line {line}, pick a tag the text doesn't contain.{stack}",
        if text.ends_with('.') { "" } else { "." },
        line = collision.line,
        opener = collision.opener,
    );
    Diagnostic { message, ..error }
}

/// `CodeModeTool.prepare(code)`: the program `code` runs, its input blocks taken out and the rest checked to compile,
/// or the diagnostic it fails with before running.
pub fn prepare(code: &str) -> Result<Prepared, Diagnostic> {
    let blocks = parse(code)?;
    compile(&blocks.code).map_err(|error| explain(&blocks, error))?;
    Ok(Prepared { code: blocks.code, inputs: blocks.inputs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openers_are_lenient_about_spacing_and_quotes() {
        assert_eq!(opener("// @input: a <<'EOF'"), Some(("a", "EOF")));
        assert_eq!(opener("//@input:tight<<'EOF'"), Some(("tight", "EOF")));
        assert_eq!(opener("  // @input: b <<EOF  "), Some(("b", "EOF")));
        assert_eq!(opener("// @input: c << \"EOF\""), Some(("c", "EOF")));
        assert_eq!(opener("// @input: d <<'EOF"), None);
        assert_eq!(opener("// @input: d <<EOF'"), None);
        assert_eq!(opener("// @input: d <<'EOF\""), None);
        assert_eq!(opener("// @input: 1d <<EOF"), None);
        assert_eq!(opener("// input: d <<EOF"), None);
    }

    // codemode-input-blocks.test.ts (2.7.0), describe "CodeModeInputBlocks.parse".
    fn join(lines: &[&str]) -> String {
        lines.join("\n")
    }

    fn inputs(parsed: &Parsed) -> Vec<(&str, &str)> {
        parsed.inputs.iter().flatten().map(|(k, v)| (k.as_str(), v.as_str())).collect()
    }

    #[test]
    fn ignores_trailing_spaces_and_tabs_on_closing_tags_and_collisions() {
        let parsed = parse(&join(&["// @input: body <<'END'", "hello", "END  \t", "return inputs.body"])).unwrap();
        assert_eq!(inputs(&parsed), [("body", "hello")]);
        let collided = parse(&join(&["// @input: script <<'EOF'", "cat <<EOF", "EOF", "echo done", "EOF \t"])).unwrap();
        assert_eq!(collided.collision, Some(Collision { line: 5, opener: 1 }));
        // Other white space is not trimmed: a form feed keeps the line from closing the block.
        assert!(parse(&join(&["// @input: body <<'END'", "hello", "END\u{c}"])).is_err());
        // A CRLF closing line with trailing spaces before the \r.
        let crlf = parse("// @input: body <<'END'\r\nhello\r\nEND \t\r\nreturn inputs.body").unwrap();
        assert_eq!(inputs(&crlf), [("body", "hello")]);
    }

    #[test]
    fn does_not_treat_a_commented_tag_as_a_closer_and_hints_when_the_block_is_unclosed() {
        let closed = parse(&join(&["// @input: body <<'END'", "const x = 1", "// END", "END", "return inputs.body"])).unwrap();
        assert_eq!(inputs(&closed), [("body", "const x = 1\n// END")]);
        for tag in ["END", "EOF"] {
            let opener = format!("// @input: body <<'{tag}'");
            let comment = format!("// {tag}");
            let error = parse(&join(&[&opener, "hello", &comment, "return inputs.body"])).unwrap_err();
            assert_eq!(
                error.message,
                format!("SyntaxError: input block \"body\" has no closing {tag} line (line 3 is a comment; close with a line of just {tag}, not a comment)\n    at <program>:1:1")
            );
            assert_eq!(error.kind, DiagnosticKind::ParseError);
        }
    }

    #[test]
    fn rejects_unclosed_input_blocks_after_code_starts_including_commented_closers() {
        let unclosed = parse(&join(&["const x = 1", "// @input: note <<'EOF'", "hello", "return x"])).unwrap_err();
        assert_eq!(unclosed.message, "SyntaxError: input block \"note\" has no closing EOF line\n    at <program>:2:1");
        let commented = parse(&join(&["const x = 1", "// @input: note <<'EOF'", "hello", "// EOF", "return x"])).unwrap_err();
        assert_eq!(
            commented.message,
            "SyntaxError: input block \"note\" has no closing EOF line (line 4 is a comment; close with a line of just EOF, not a comment)\n    at <program>:2:1"
        );
    }

    #[test]
    fn ignores_unmatched_openers_inside_multi_line_template_literals_and_block_comments() {
        let source = join(&["const s = `", "// @input: note <<'EOF'", "`", "return s"]);
        let in_template = parse(&source).unwrap();
        assert_eq!((in_template.inputs, in_template.code), (None, source));
        let source = join(&["/*", "// @input: note <<'EOF'", "*/", "return 1"]);
        let in_comment = parse(&source).unwrap();
        assert_eq!((in_comment.inputs, in_comment.code), (None, source));
    }

    // `scanLine`, each branch: an escape skips the next character in code, strings and templates but not in a block
    // comment; a line comment ends the line in the state it began with; a string does not outlive its line.
    #[test]
    fn scans_lines_for_templates_and_block_comments() {
        use Scan::*;
        for (line, from, to) in [
            ("const a = 1", Code, Code),
            ("const s = `", Code, Template),
            ("const s = `a` + `", Code, Template),
            ("still ${x} text", Template, Template),
            ("end` + 1", Template, Code),
            ("an escaped \\` stays", Template, Template),
            ("/* open", Code, BlockComment),
            ("/* open */ closed", Code, Code),
            ("text \\*/ still closes */", BlockComment, Code),
            ("text", BlockComment, BlockComment),
            ("// a comment with ` and /*", Code, Code),
            ("const q = '`'", Code, Code),
            ("const q = \"/*\"", Code, Code),
            ("const q = 'unclosed ` and /*", Code, Code),
            ("const r = \\`", Code, Code),
            ("a /* b */ `", Code, Template),
            ("` /* inside a template", Code, Template),
        ] {
            assert!(scan_line(line, from) == to, "{line:?}");
        }
        // An opener with no closer after a template that closed is an error again.
        let error = parse(&join(&["const s = `", "`", "// @input: note <<'EOF'"])).unwrap_err();
        assert_eq!(error.message, "SyntaxError: input block \"note\" has no closing EOF line\n    at <program>:3:1");
        // An opener with a closer is a block wherever it stands, also inside a template (upstream looks for the closer
        // before it looks at the state).
        let inside = parse(&join(&["const s = `", "// @input: note <<'EOF'", "text", "EOF", "`"])).unwrap();
        assert_eq!(inputs(&inside), [("note", "text")]);
    }

    // codemode-input-blocks.test.ts (2.4.5), describe "CodeModeInputBlocks.explain".
    fn parsed() -> Parsed {
        parse(&["// @input: script <<'EOF'", "cat <<EOF", "EOF", "echo done", "EOF"].join("\n")).unwrap()
    }
    const HINT: &str = "Line 5 equals the tag of the input block opened at line 1; if the block ended early before line 5, pick a tag the text doesn't contain.";

    #[test]
    fn puts_the_hint_before_the_stack_line_a_syntax_error_ends_with() {
        let error = Diagnostic {
            kind: DiagnosticKind::ParseError,
            message: "SyntaxError: Unexpected token. Code must be plain JavaScript written as a program body.\n    at <program>:4:6".into(),
            location: Some(Location { line: 4, column: 6 }),
            suggestions: None,
        };
        assert_eq!(
            explain(&parsed(), error).message,
            format!("SyntaxError: Unexpected token. Code must be plain JavaScript written as a program body. {HINT}\n    at <program>:4:6")
        );
    }

    #[test]
    fn appends_the_hint_to_a_message_with_no_stack_line() {
        let error = Diagnostic::new(DiagnosticKind::ParseError, "SyntaxError: Unexpected token");
        assert_eq!(explain(&parsed(), error).message, format!("SyntaxError: Unexpected token. {HINT}"));
    }

    #[test]
    fn only_parse_errors_get_the_hint() {
        let error = Diagnostic::new(DiagnosticKind::ExecutionFailure, "Error: x");
        assert_eq!(explain(&parsed(), error.clone()), error);
    }
}

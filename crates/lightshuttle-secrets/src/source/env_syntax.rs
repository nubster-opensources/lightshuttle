//! Grammar of the `.env` file format.
//!
//! The parser walks the whole content with a cursor instead of splitting it into lines, so a
//! quoted value can span several lines. Every error message comes from [`SyntaxProblem`], whose
//! texts are fixed: file content is never interpolated into a message.

use std::collections::HashMap;
use std::path::Path;

use crate::error::SecretError;

/// A syntax problem, described by a fixed message that never contains file content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyntaxProblem {
    /// A line has no `=` separator.
    MissingSeparator,
    /// The key before `=` is empty.
    EmptyKey,
    /// A quoted value is never closed.
    UnterminatedQuote,
    /// Something other than blanks or a comment follows a closing quote.
    TrailingContentAfterQuote,
}

impl std::fmt::Display for SyntaxProblem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::MissingSeparator => "expected KEY=VALUE",
            Self::EmptyKey => "empty key",
            Self::UnterminatedQuote => "unterminated quoted value (opened at this line)",
            Self::TrailingContentAfterQuote => "unexpected content after closing quote",
        };
        formatter.write_str(text)
    }
}

/// A non-fatal remark about a line, reported without the value it concerns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EnvSyntaxWarning {
    /// One-based line number in the file.
    pub(super) line: usize,
    /// What was noticed, phrased for the user, never containing the value.
    pub(super) kind: EnvSyntaxWarningKind,
}

/// The kinds of remark the parser can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(super) enum EnvSyntaxWarningKind {
    /// A double-quoted value holds `\n`, `\r`, `\t` or `\\`, kept literally in 0.6.x and
    /// interpreted from 0.7.0.
    BackslashSequenceKeptLiterally,
}

impl std::fmt::Display for EnvSyntaxWarningKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::BackslashSequenceKeptLiterally => {
                "backslash sequences in double-quoted values are kept literally and will be \
                 interpreted from 0.7.0; use single quotes to keep the text literal"
            }
        };
        formatter.write_str(text)
    }
}

/// Parses the whole content of a `.env` file into its entries.
///
/// Later duplicates of a key replace earlier ones. `path` is only used to build errors. The
/// line reported for an error is the line where the offending entry starts.
#[cfg(test)]
pub(super) fn parse_env_content(
    content: &str,
    path: &Path,
) -> Result<HashMap<String, String>, SecretError> {
    parse_env_content_with_warnings(content, path).map(|(entries, _warnings)| entries)
}

/// Parses like [`parse_env_content`] and also returns the remarks about the content.
///
/// A warning carries a line number and a fixed kind, never the value it concerns.
#[allow(
    clippy::type_complexity,
    reason = "the pair is read once by the caller"
)]
pub(super) fn parse_env_content_with_warnings(
    content: &str,
    path: &Path,
) -> Result<(HashMap<String, String>, Vec<EnvSyntaxWarning>), SecretError> {
    let mut entries = HashMap::new();
    let mut warnings = Vec::new();
    let mut rest = content;

    loop {
        rest = rest.trim_start_matches(is_blank);
        if rest.is_empty() {
            break;
        }
        if let Some(after_newline) = skip_empty_line(rest) {
            rest = after_newline;
            continue;
        }

        let entry_start = rest;
        let offset = content.len() - entry_start.len();
        let line = content[..offset].matches('\n').count() + 1;
        match parse_entry(rest) {
            Ok(entry) => {
                if entry.has_backslash_sequence {
                    warnings.push(EnvSyntaxWarning {
                        line,
                        kind: EnvSyntaxWarningKind::BackslashSequenceKeptLiterally,
                    });
                }
                entries.insert(entry.key, entry.value);
                rest = entry.rest;
            }
            Err(problem) => {
                return Err(SecretError::InvalidSyntax {
                    path: path.to_path_buf(),
                    line,
                    message: problem.to_string(),
                });
            }
        }
    }

    Ok((entries, warnings))
}

/// Returns the input after a line break or a comment line, or `None` for an entry.
fn skip_empty_line(input: &str) -> Option<&str> {
    if input.starts_with('#') || input.starts_with('\n') || input.starts_with("\r\n") {
        Some(after_line(input))
    } else {
        None
    }
}

/// One parsed `KEY=VALUE` entry and where the parser stands after it.
struct ParsedEntry<'a> {
    key: String,
    value: String,
    /// The input positioned at the next line.
    rest: &'a str,
    /// A double-quoted value held `\n`, `\r`, `\t` or `\\`, kept literally.
    has_backslash_sequence: bool,
}

/// A parsed value and where the parser stands after it.
struct ParsedValue<'a> {
    text: String,
    rest: &'a str,
    has_backslash_sequence: bool,
}

impl<'a> ParsedValue<'a> {
    fn plain(text: String, rest: &'a str) -> Self {
        Self {
            text,
            rest,
            has_backslash_sequence: false,
        }
    }
}

/// Reads one `KEY=VALUE` entry, with its optional `export` prefix.
fn parse_entry(input: &str) -> Result<ParsedEntry<'_>, SyntaxProblem> {
    let input = strip_export_prefix(input);
    let line_end = input.find('\n').unwrap_or(input.len());
    let Some(separator) = input[..line_end].find('=') else {
        return Err(SyntaxProblem::MissingSeparator);
    };
    let key = input[..separator].trim();
    if key.is_empty() {
        return Err(SyntaxProblem::EmptyKey);
    }
    let value = parse_value(&input[separator + 1..])?;
    Ok(ParsedEntry {
        key: key.to_owned(),
        value: value.text,
        rest: value.rest,
        has_backslash_sequence: value.has_backslash_sequence,
    })
}

/// Strips an optional `export` keyword followed by horizontal whitespace.
///
/// `export KEY=VALUE` and `export<TAB>KEY=VALUE` both yield `KEY=VALUE`, while
/// `exportKEY=VALUE` is left untouched because `export` is part of the key.
fn strip_export_prefix(input: &str) -> &str {
    input
        .strip_prefix("export")
        .filter(|rest| rest.starts_with(is_blank))
        .map_or(input, |rest| rest.trim_start_matches(is_blank))
}

/// Reads one value starting right after `=`; the rest of the input is positioned at the next
/// line.
fn parse_value(input: &str) -> Result<ParsedValue<'_>, SyntaxProblem> {
    let input = input.trim_start_matches(is_blank);
    if input.starts_with('"') {
        parse_double_quoted(input)
    } else if input.starts_with('\'') {
        parse_single_quoted(input).map(|(text, rest)| ParsedValue::plain(text, rest))
    } else {
        let (text, rest) = parse_unquoted(input);
        Ok(ParsedValue::plain(text, rest))
    }
}

/// Reads a double-quoted value, interpreting only `\"`.
///
/// The closing quote is the first `"` that no backslash precedes. Every other backslash
/// sequence is kept as written, as 0.6.0 did, so `C:\new` stays `C:\new`. A `\n`, `\r`, `\t` or
/// `\\` is reported through the returned flag because 0.7.0 will interpret it.
fn parse_double_quoted(input: &str) -> Result<ParsedValue<'_>, SyntaxProblem> {
    let body = &input[1..];
    let mut text = String::new();
    let mut has_backslash_sequence = false;
    let mut characters = body.char_indices().peekable();

    while let Some((index, character)) = characters.next() {
        match character {
            '"' => {
                let rest = expect_end_of_line(&body[index + 1..])?;
                return Ok(ParsedValue {
                    text,
                    rest,
                    has_backslash_sequence,
                });
            }
            '\\' => match characters.peek().map(|&(_, next)| next) {
                Some('"') => {
                    characters.next();
                    text.push('"');
                }
                next => {
                    has_backslash_sequence |= matches!(next, Some('n' | 'r' | 't' | '\\'));
                    text.push('\\');
                }
            },
            '\r' if characters.peek().is_some_and(|&(_, next)| next == '\n') => {}
            other => text.push(other),
        }
    }

    Err(SyntaxProblem::UnterminatedQuote)
}

/// Reads a single-quoted value verbatim.
fn parse_single_quoted(input: &str) -> Result<(String, &str), SyntaxProblem> {
    let body = &input[1..];
    let Some(end) = body.find('\'') else {
        return Err(SyntaxProblem::UnterminatedQuote);
    };
    let value = body[..end].replace("\r\n", "\n");
    let rest = expect_end_of_line(&body[end + 1..])?;
    Ok((value, rest))
}

/// Reads an unquoted value up to an inline comment or the end of the line.
///
/// A `#` opens a comment only after a space, as in 0.6.0. At the start of the value or after
/// a tab it belongs to the value.
fn parse_unquoted(input: &str) -> (String, &str) {
    let line_end = input.find('\n').unwrap_or(input.len());
    let line = &input[..line_end];
    let mut value_end = line.len();
    let mut previous_is_space = false;
    for (index, character) in line.char_indices() {
        if character == '#' && previous_is_space {
            value_end = index;
            break;
        }
        previous_is_space = character == ' ';
    }
    let value = line[..value_end].trim_end_matches(|c: char| is_blank(c) || c == '\r');
    (value.to_owned(), after_line(input))
}

/// Accepts only blanks and an optional comment up to the end of the line.
fn expect_end_of_line(input: &str) -> Result<&str, SyntaxProblem> {
    let line_end = input.find('\n').unwrap_or(input.len());
    let line = input[..line_end].trim_end_matches('\r');
    let after_blanks = line.trim_start_matches(is_blank);
    let has_blank = after_blanks.len() < line.len();
    if after_blanks.is_empty() || (has_blank && after_blanks.starts_with('#')) {
        Ok(after_line(input))
    } else {
        Err(SyntaxProblem::TrailingContentAfterQuote)
    }
}

/// Returns the input after the next line break, or an empty slice at the end of the input.
fn after_line(input: &str) -> &str {
    input.find('\n').map_or("", |index| &input[index + 1..])
}

/// A space or a tab: the only blanks the grammar knows.
fn is_blank(character: char) -> bool {
    character == ' ' || character == '\t'
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use super::{
        EnvSyntaxWarningKind, SyntaxProblem, parse_env_content, parse_env_content_with_warnings,
    };
    use crate::error::SecretError;

    const SECRET_MARKER: &str = "TOPSECRETVALUE";

    fn parse(content: &str) -> HashMap<String, String> {
        parse_env_content(content, Path::new(".env")).expect("content should parse")
    }

    fn value_of(content: &str, key: &str) -> Option<String> {
        parse(content).get(key).cloned()
    }

    fn failure_of(content: &str) -> Option<(usize, String)> {
        match parse_env_content(content, Path::new(".env")) {
            Err(SecretError::InvalidSyntax { line, message, .. }) => Some((line, message)),
            _ => None,
        }
    }

    #[test]
    fn a_double_quoted_newline_sequence_is_kept_literally() {
        assert_eq!(value_of("A=\"x\\ny\"\n", "A").as_deref(), Some("x\\ny"));
    }

    #[test]
    fn a_double_quoted_windows_path_is_kept_literally() {
        assert_eq!(
            value_of("D=\"C:\\new\\temp\"\n", "D").as_deref(),
            Some("C:\\new\\temp")
        );
    }

    #[test]
    fn a_double_quoted_double_backslash_is_kept_literally() {
        assert_eq!(
            value_of("U=\"\\\\srv\\share\"\n", "U").as_deref(),
            Some("\\\\srv\\share")
        );
    }

    #[test]
    fn an_escaped_quote_is_still_read() {
        assert_eq!(value_of("A=\"p\\\"ss\"\n", "A").as_deref(), Some("p\"ss"));
    }

    #[test]
    fn a_backslash_sequence_raises_a_warning_with_its_line() {
        let content = format!("A=1\nB=2\nD=\"C:\\new{SECRET_MARKER}\"\n");
        let (_entries, warnings) = parse_env_content_with_warnings(&content, Path::new(".env"))
            .expect("content should parse");
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].line, 3);
        assert_eq!(
            warnings[0].kind,
            EnvSyntaxWarningKind::BackslashSequenceKeptLiterally
        );
        let text = warnings[0].kind.to_string();
        assert!(!text.contains(SECRET_MARKER));
        assert!(!text.contains("new"));
    }

    #[test]
    fn a_value_starting_with_a_hash_is_kept() {
        assert_eq!(value_of("P=#Secr3t\n", "P").as_deref(), Some("#Secr3t"));
    }

    #[test]
    fn a_hash_after_a_tab_is_kept() {
        assert_eq!(value_of("C=x\t#c\n", "C").as_deref(), Some("x\t#c"));
    }

    #[test]
    fn a_hash_after_a_space_starts_a_comment() {
        assert_eq!(value_of("C=x #c\n", "C").as_deref(), Some("x"));
    }

    #[test]
    fn single_quotes_stay_literal() {
        let (entries, warnings) = parse_env_content_with_warnings("A='x\\ny'\n", Path::new(".env"))
            .expect("content should parse");
        assert_eq!(entries.get("A").map(String::as_str), Some("x\\ny"));
        assert!(warnings.is_empty());
    }

    #[test]
    fn escaped_double_quote_is_read() {
        assert_eq!(value_of("A=\"p\\\"ss\"\n", "A").as_deref(), Some("p\"ss"));
    }

    #[test]
    fn escaped_backslash_and_newline_sequences() {
        assert_eq!(
            value_of("A=\"a\\\\b\\nc\"\n", "A").as_deref(),
            Some("a\\\\b\\nc")
        );
    }

    #[test]
    fn unknown_escape_keeps_the_backslash() {
        assert_eq!(
            value_of("A=\"C:\\data\"\n", "A").as_deref(),
            Some("C:\\data")
        );
    }

    #[test]
    fn single_quotes_are_literal() {
        assert_eq!(value_of("A='p\\\"ss'\n", "A").as_deref(), Some("p\\\"ss"));
    }

    #[test]
    fn trailing_content_after_closing_quote_is_an_error() {
        let (line, message) = failure_of("I=\"a\"b\"\n").expect("should be a syntax error");
        assert_eq!(line, 1);
        assert_eq!(
            message,
            SyntaxProblem::TrailingContentAfterQuote.to_string()
        );
        assert!(message.contains("after closing quote"));
    }

    #[test]
    fn unterminated_double_quote_is_an_error() {
        let (line, message) = failure_of("OK=1\nF=\"multi\n").expect("should be a syntax error");
        assert_eq!(line, 2);
        assert!(message.contains("unterminated"));
    }

    #[test]
    fn unterminated_single_quote_is_an_error() {
        let (line, message) = failure_of("F='x\n").expect("should be a syntax error");
        assert_eq!(line, 1);
        assert!(message.contains("unterminated"));
    }

    #[test]
    fn multiline_double_quoted_value_is_supported() {
        let content = "KEY=\"-----BEGIN KEY-----\nMIIEabc=\nxyz==\n-----END KEY-----\"\n";
        let entries = parse(content);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries.get("KEY").map(String::as_str),
            Some("-----BEGIN KEY-----\nMIIEabc=\nxyz==\n-----END KEY-----")
        );
    }

    #[test]
    fn multiline_single_quoted_value_is_supported() {
        let entries = parse("KEY='line one\nline=two'\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries.get("KEY").map(String::as_str),
            Some("line one\nline=two")
        );
    }

    #[test]
    fn multiline_value_with_crlf_is_normalised() {
        assert_eq!(
            value_of("KEY=\"a\r\nb\"\r\n", "KEY").as_deref(),
            Some("a\nb")
        );
    }

    #[test]
    fn multiline_unterminated_reports_the_opening_line() {
        let (line, message) =
            failure_of("OK=1\nKEY=\"first\nsecond\nthird\n").expect("should be a syntax error");
        assert_eq!(line, 2);
        assert!(message.contains("unterminated"));
    }

    #[test]
    fn hash_after_a_space_starts_a_comment_in_an_unquoted_value() {
        assert_eq!(value_of("C=val # c\n", "C").as_deref(), Some("val"));
    }

    #[test]
    fn hash_as_first_character_of_the_value_is_kept() {
        assert_eq!(value_of("H= #x\n", "H").as_deref(), Some("#x"));
    }

    #[test]
    fn hash_glued_to_the_value_is_kept() {
        assert_eq!(
            value_of("URL=https://e.com/p#frag\n", "URL").as_deref(),
            Some("https://e.com/p#frag")
        );
    }

    #[test]
    fn comment_after_closing_quote_is_accepted() {
        assert_eq!(value_of("K=\"v\" # c\n", "K").as_deref(), Some("v"));
        assert_eq!(value_of("K='v'\t#c\n", "K").as_deref(), Some("v"));
    }

    #[test]
    fn hash_glued_to_closing_quote_is_an_error() {
        let (line, _message) = failure_of("K=\"v\"#c\n").expect("should be a syntax error");
        assert_eq!(line, 1);
    }

    #[test]
    fn error_messages_never_contain_file_content() {
        let cases = [
            format!("{SECRET_MARKER}\n"),
            format!("={SECRET_MARKER}\n"),
            format!("KEY=\"{SECRET_MARKER}\nsecond line\n"),
            format!("KEY='{SECRET_MARKER}\n"),
            format!("KEY=\"{SECRET_MARKER}\"{SECRET_MARKER}\n"),
        ];
        for content in &cases {
            let error = parse_env_content(content, Path::new(".env"))
                .expect_err("faulty content should be rejected");
            assert!(
                !error.to_string().contains(SECRET_MARKER),
                "error leaked content for {content:?}"
            );
        }
    }

    #[test]
    fn syntax_problem_display_is_static() {
        let expectations = [
            (SyntaxProblem::MissingSeparator, "expected KEY=VALUE"),
            (SyntaxProblem::EmptyKey, "empty key"),
            (
                SyntaxProblem::UnterminatedQuote,
                "unterminated quoted value (opened at this line)",
            ),
            (
                SyntaxProblem::TrailingContentAfterQuote,
                "unexpected content after closing quote",
            ),
        ];
        for (problem, expected) in expectations {
            match problem {
                SyntaxProblem::MissingSeparator
                | SyntaxProblem::EmptyKey
                | SyntaxProblem::UnterminatedQuote
                | SyntaxProblem::TrailingContentAfterQuote => {}
            }
            assert_eq!(problem.to_string(), expected);
        }
    }
}

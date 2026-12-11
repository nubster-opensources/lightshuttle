//! `.env` file source implementation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::SecretError;
use crate::source::SecretSource;
use crate::source::env_syntax;

/// Loads secrets from a `.env` file.
///
/// This struct parses a `.env` file at construction time and caches the key-value pairs.
/// Once constructed, the source can be cloned and reused; each call to [`load`] returns
/// a copy of the cached map.
///
/// # Supported syntax
///
/// - `KEY=VALUE`: plain value, read up to an inline comment or the end of the line
/// - `KEY="quoted value"`: the escapes `\"`, `\\`, `\n`, `\r` and `\t` are interpreted; any
///   other backslash is kept as is
/// - `KEY='quoted value'`: literal, no escape sequence
/// - Quoted values may span several lines (a PEM key, for instance)
/// - `export KEY=VALUE`: optional `export` prefix followed by a space or a tab (ignored)
/// - `# comment`: lines starting with `#` are skipped; blank lines are ignored
/// - Inline comments: a `#` that is the first character of the value or follows a space or a
///   tab, outside quotes. Only blanks and a comment may follow a closing quote
/// - UTF-8 BOM: stripped from the start of the file if present
///
/// An unterminated quote or content after a closing quote is a syntax error. Errors name the
/// file and the line and never echo file content.
///
/// # Errors
///
/// Construction fails if the file does not exist, is unreadable, or contains invalid syntax.
/// Use [`load_optional`] for paths that may not exist.
///
/// [`load`]: SecretSource::load
/// [`load_optional`]: EnvFileSource::load_optional
#[derive(Debug)]
pub struct EnvFileSource {
    path: PathBuf,
    entries: HashMap<String, String>,
}

impl EnvFileSource {
    /// Load from `path`, requiring the file to exist.
    ///
    /// Returns [`SecretError::FileNotFound`] if the file does not exist, or
    /// [`SecretError::Io`] if the file is unreadable. Use this when the path
    /// was explicitly provided by the user (e.g. via `--env-file` CLI flag).
    ///
    /// For optional files (like the default `.env`), use [`load_optional`] instead.
    ///
    /// # Errors
    ///
    /// Returns an error if the file does not exist, cannot be read, or contains invalid syntax.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use lightshuttle_secrets::EnvFileSource;
    ///
    /// let source = EnvFileSource::load(".env")?;
    /// println!("Loaded {} secrets", source.len());
    /// # Ok::<(), lightshuttle_secrets::SecretError>(())
    /// ```
    ///
    /// [`load_optional`]: EnvFileSource::load_optional
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, SecretError> {
        let path = path.into();
        if !path.exists() {
            return Err(SecretError::FileNotFound(path));
        }
        let entries = parse_env_file(&path)?;
        Ok(Self { path, entries })
    }

    /// Load from `path` if it exists, returning `None` if the file is absent.
    ///
    /// This is useful for optional configuration files like the default `.env` path.
    /// If the file is absent, no error is raised. If the file exists but is malformed,
    /// an error is returned.
    ///
    /// # Errors
    ///
    /// Returns an error only if the file exists but cannot be read or contains invalid syntax.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use lightshuttle_secrets::EnvFileSource;
    ///
    /// if let Some(source) = EnvFileSource::load_optional(".env")? {
    ///     println!("Using {} secrets", source.len());
    /// } else {
    ///     println!("No .env file; using defaults");
    /// }
    /// # Ok::<(), lightshuttle_secrets::SecretError>(())
    /// ```
    pub fn load_optional(path: impl Into<PathBuf>) -> Result<Option<Self>, SecretError> {
        let path = path.into();
        if !path.exists() {
            return Ok(None);
        }
        let entries = parse_env_file(&path)?;
        Ok(Some(Self { path, entries }))
    }

    /// Number of entries loaded from the file.
    ///
    /// Returns the count of successfully parsed `KEY=VALUE` pairs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the file contained no entries.
    ///
    /// This is `true` if the file was empty, contained only comments and blank lines,
    /// or was otherwise parsed to zero key-value pairs.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl SecretSource for EnvFileSource {
    fn load(&self) -> Result<HashMap<String, String>, SecretError> {
        Ok(self.entries.clone())
    }

    fn source_name(&self) -> &str {
        self.path.to_str().unwrap_or(".env")
    }
}

fn parse_env_file(path: &Path) -> Result<HashMap<String, String>, SecretError> {
    let content = std::fs::read_to_string(path).map_err(|source| SecretError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    // Editors on Windows frequently prepend a UTF-8 byte-order mark; strip it
    // so the first key is not silently misnamed with a leading `\u{feff}`.
    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);

    let (entries, warnings) = env_syntax::parse_env_content_with_warnings(content, path)?;
    for warning in &warnings {
        tracing::warn!(
            file = %path.display(),
            line = warning.line,
            "{}",
            warning.kind
        );
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn write_env(content: &str) -> (tempfile::NamedTempFile, PathBuf) {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(content.as_bytes()).unwrap();
        let path = f.path().to_path_buf();
        (f, path)
    }

    #[test]
    fn parse_plain_key_value() {
        let (_f, path) = write_env("DB_URL=postgres://localhost/db\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["DB_URL"], "postgres://localhost/db");
    }

    #[test]
    fn parse_double_quoted_value() {
        let (_f, path) = write_env("SECRET=\"hello world\"\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["SECRET"], "hello world");
    }

    #[test]
    fn parse_single_quoted_value() {
        let (_f, path) = write_env("TOKEN='abc123'\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["TOKEN"], "abc123");
    }

    #[test]
    fn skip_comments_and_blank_lines() {
        let (_f, path) = write_env("# comment\n\nKEY=val\n");
        let src = EnvFileSource::load(&path).unwrap();
        assert_eq!(src.len(), 1);
    }

    #[test]
    fn strip_export_prefix() {
        let (_f, path) = write_env("export API_KEY=secret\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["API_KEY"], "secret");
    }

    #[test]
    fn strip_inline_comment() {
        let (_f, path) = write_env("PORT=8080 # default port\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["PORT"], "8080");
    }

    #[test]
    fn load_optional_absent_returns_none() {
        let result = EnvFileSource::load_optional("/nonexistent/.env").unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn load_explicit_absent_returns_error() {
        let err = EnvFileSource::load("/nonexistent/.env").unwrap_err();
        assert!(matches!(err, SecretError::FileNotFound(_)));
    }

    #[test]
    fn invalid_line_returns_error() {
        let (_f, path) = write_env("NOT_A_VALID_LINE\n");
        let err = EnvFileSource::load(&path).unwrap_err();
        assert!(matches!(err, SecretError::InvalidSyntax { line: 1, .. }));
    }

    #[test]
    fn strips_utf8_bom_from_first_key() {
        let (_f, path) = write_env("\u{feff}FIRST=value\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["FIRST"], "value");
        assert!(!map.contains_key("\u{feff}FIRST"));
    }

    #[test]
    fn quoted_value_with_inline_comment_drops_the_comment_and_quotes() {
        let (_f, path) = write_env("KEY=\"val\" # trailing comment\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["KEY"], "val");
    }

    #[test]
    fn hash_inside_quotes_is_preserved() {
        let (_f, path) = write_env("PASSWORD=\"a b#c #d\"\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["PASSWORD"], "a b#c #d");
    }

    #[test]
    fn unquoted_value_without_space_hash_keeps_fragment() {
        let (_f, path) = write_env("URL=https://example.com/p#frag\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["URL"], "https://example.com/p#frag");
    }

    #[test]
    fn strip_export_prefix_with_tab() {
        let (_f, path) = write_env("export\tAPI_KEY=secret\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["API_KEY"], "secret");
    }

    #[test]
    fn export_glued_to_key_is_not_stripped() {
        let (_f, path) = write_env("exportAPI_KEY=secret\n");
        let src = EnvFileSource::load(&path).unwrap();
        let map = SecretSource::load(&src).unwrap();
        assert_eq!(map["exportAPI_KEY"], "secret");
    }
}

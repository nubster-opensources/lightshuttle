//! Generation of the reference documentation pages.
//!
//! Each target (`manifest`, `cli`) renders a set of markdown pages from a
//! single source of truth, writes them under the book, and is verified fresh
//! by CI so the reference can never drift. The page model and the write/verify
//! gate are shared here; the per-target rendering lives in the submodules.

mod cli;
mod manifest;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

/// One generated page: its path under the book and its markdown body.
struct GeneratedPage {
    path: PathBuf,
    body: String,
}

/// `doc-gen <target> [--check]`: regenerate or verify generated documentation.
pub(crate) fn cmd(args: &[String]) -> Result<()> {
    let check = args.iter().any(|a| a == "--check");
    match args.first().map(String::as_str) {
        Some("manifest") => manifest::manifest(check),
        Some("cli") => cli::cli(check),
        Some(other) if !other.starts_with("--") => bail!("unknown doc-gen target: {other}"),
        _ => bail!("usage: cargo xtask doc-gen <manifest|cli> [--check]"),
    }
}

/// Build a page under `dir` with a trailing newline.
fn page(dir: &str, name: &str, mut body: String) -> GeneratedPage {
    if !body.ends_with('\n') {
        body.push('\n');
    }
    GeneratedPage {
        path: PathBuf::from(dir).join(name),
        body,
    }
}

/// Write every page (regenerate) or fail on any stale page (`--check`).
///
/// `target` is the `doc-gen` subcommand name, used both in the up-to-date
/// message and in the remediation hint printed when a page is stale.
fn write_or_check(target: &str, dir: &str, pages: &[GeneratedPage], check: bool) -> Result<()> {
    if check {
        let mut stale = Vec::new();
        for page in pages {
            // Normalise CRLF to LF so the gate stays platform-independent
            // when git autocrlf has rewritten line endings on checkout.
            let actual = std::fs::read_to_string(&page.path)
                .unwrap_or_default()
                .replace("\r\n", "\n");
            if actual != page.body {
                stale.push(page.path.display().to_string());
            }
        }
        if !stale.is_empty() {
            bail!(
                "stale generated page(s): {}; run `cargo xtask doc-gen {target}`",
                stale.join(", ")
            );
        }
        println!("doc-gen {target}: {} page(s) up to date", pages.len());
    } else {
        std::fs::create_dir_all(dir).with_context(|| format!("failed to create {dir}"))?;
        for page in pages {
            std::fs::write(&page.path, &page.body)
                .with_context(|| format!("failed to write {}", page.path.display()))?;
        }
        println!("doc-gen {target}: wrote {} page(s)", pages.len());
    }
    Ok(())
}

/// Turn rustdoc intra-doc links into plain code spans.
///
/// A doc comment may link another item as ``[`crate::Manifest::validate`]``,
/// which rustdoc resolves but a markdown page cannot. The brackets are dropped
/// and the `crate::` prefix removed, leaving `Manifest::validate`. Genuine
/// markdown links (a `(` right after the closing bracket) are left alone.
fn plain_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("[`") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find("`]") {
            Some(end) if !after[end + 2..].starts_with('(') && !after[..end].contains('`') => {
                out.push('`');
                out.push_str(
                    after[..end]
                        .strip_prefix("crate::")
                        .unwrap_or(&after[..end]),
                );
                out.push('`');
                rest = &after[end + 2..];
            }
            _ => {
                out.push_str("[`");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Collapse whitespace and escape table separators so prose fits one table cell.
fn cell(text: &str) -> String {
    plain_links(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}

#[cfg(test)]
mod plain_links_tests {
    use super::plain_links;

    #[test]
    fn intra_doc_links_become_code_spans() {
        assert_eq!(
            plain_links("see [`crate::Manifest::validate`] and [`Healthcheck`]."),
            "see `Manifest::validate` and `Healthcheck`."
        );
    }

    #[test]
    fn real_markdown_links_are_kept() {
        let text = "read [`docs`](https://example.com) and an open [` bracket";
        assert_eq!(plain_links(text), text);
    }
}

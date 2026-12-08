//! Refuses a `RunRequest` struct expression without a base in the integration tests of
//! `pandra-ops`, so a new field of `RunRequest` changes the common fixture alone.

use std::path::Path;

use syn::ext::IdentExt as _;
use syn::visit::{self, Visit};

/// The tests whose `RunRequest` literals the check reads.
const TREE: &str = "crates/pandra-ops/tests";

/// The common fixture, the one file that writes every field of `RunRequest`.
const FIXTURE: &str = "crates/pandra-ops/tests/it/common/runs.rs";

/// Fails on a `RunRequest` struct expression without a base in a file under [`TREE`] other than
/// [`FIXTURE`], and on a file there that does not parse.
pub(crate) fn run_requests() -> Result<(), u8> {
    super::check_rust_files(
        &[TREE],
        |relative| relative == Path::new(FIXTURE),
        check_file,
        "RunRequest literals without a base in pandra-ops' integration tests: build each from the common fixture with struct-update syntax, as RunRequest { prompt: ..., ..request() } with request from crates/pandra-ops/tests/it/common/runs.rs, so a new field of RunRequest changes one test",
    )
}

/// Adds `{relative}:{line}: {code}` to `found` for each literal of `text` without a base, or the
/// parse error when `text` does not parse.
fn check_file(relative: &Path, text: &str, found: &mut Vec<String>) {
    match literals_without_a_base(text) {
        Ok(lines) => {
            let source: Vec<&str> = text.lines().collect();
            for line in lines {
                found.push(format!(
                    "{}:{line}: {}",
                    relative.display(),
                    source[line - 1].trim()
                ));
            }
        }
        Err(error) => found.push(format!("{}: cannot parse: {error}", relative.display())),
    }
}

/// The 1-based lines, in source order, of the `RunRequest` struct expressions in `text` that have
/// no `..base`, nested ones included; a struct pattern is not an expression and is never reported.
///
/// # Errors
///
/// The error of `syn` when `text` is not a Rust file it parses.
fn literals_without_a_base(text: &str) -> syn::Result<Vec<usize>> {
    let file = syn::parse_file(text)?;
    let mut finder = Finder { lines: Vec::new() };
    finder.visit_file(&file);
    // The visitor reports a struct expression before the ones inside its path's generics.
    finder.lines.sort_unstable();
    Ok(finder.lines)
}

/// Collects the lines of the struct expressions [`literals_without_a_base`] reports.
struct Finder {
    lines: Vec<usize>,
}

impl<'ast> Visit<'ast> for Finder {
    fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
        if let Some(last) = expr.path.segments.last()
            && last.ident.unraw() == "RunRequest"
            && expr.dot2_token.is_none()
        {
            // Named so cargo-shear keeps the dependency whose `span-locations` gives `start`.
            let start: proc_macro2::LineColumn = last.ident.span().start();
            self.lines.push(start.line);
        }
        visit::visit_expr_struct(self, expr);
    }
}

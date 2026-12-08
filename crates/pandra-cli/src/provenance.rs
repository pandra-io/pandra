//! The provenance lines that `agent inspect` and `session inspect` show for a package.

use pandra_console::display::{base_text, source_text};
use pandra_package::Provenance;

/// The `Source` and `Base` fields of a package's `provenance`, each where it has one.
pub(crate) fn provenance_fields(
    provenance: Option<&Provenance>,
) -> impl Iterator<Item = (&'static str, String)> {
    let source = provenance
        .and_then(|provenance| provenance.source.as_ref())
        .map(|source| ("Source", source_text(source)));
    let base = provenance
        .and_then(|provenance| provenance.base.as_ref())
        .map(|base| ("Base", base_text(base)));
    source.into_iter().chain(base)
}

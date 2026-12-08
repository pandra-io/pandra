//! The tool calls the harness's permission system refused, over every turn of a run, bounded.

/// How many refused calls keep their tool's name.
const MAX_KEPT: usize = 1000;

/// The most bytes of a tool's name that are kept.
const MAX_NAME: usize = 256;

/// The tool calls the harness's permission system refused: every call counted, and the names of
/// the first [`MAX_KEPT`] kept, each cut to [`MAX_NAME`] bytes, so a run of many turns holds at
/// most about 256 KB of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Denials {
    kept: Vec<Box<str>>,
    count: u64,
}

impl Denials {
    /// Counts a refused call of `tool`, and keeps the name's longest prefix of at most
    /// [`MAX_NAME`] bytes that ends at a character boundary, in an allocation of its own.
    pub(crate) fn push(&mut self, tool: &str) {
        self.count = self.count.saturating_add(1);
        if self.kept.len() < MAX_KEPT {
            let end = tool.floor_char_boundary(MAX_NAME);
            self.kept.push(Box::from(&tool[..end]));
        }
    }

    /// How many calls were refused.
    pub(crate) fn count(&self) -> u64 {
        self.count
    }

    /// The tools of the first refused calls, in order, one entry per call.
    pub(crate) fn kept(&self) -> &[Box<str>] {
        &self.kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denials_keep_the_first_thousand_calls_and_count_all() {
        let mut denials = Denials::default();
        for _ in 0..1000 {
            denials.push("Bash");
        }
        denials.push("Edit");
        assert_eq!(denials.count(), 1001);
        assert_eq!(denials.kept().len(), 1000);
        assert_eq!(denials.kept().last().map(AsRef::as_ref), Some("Bash"));
    }

    #[test]
    fn a_long_name_is_cut_and_kept() {
        let head = "a".repeat(255);
        let name = format!("{head}é{}", "b".repeat(40));
        let mut denials = Denials::default();
        denials.push(&name);
        assert_eq!(denials.count(), 1);
        assert_eq!(denials.kept(), [Box::<str>::from(head.as_str())]);
    }
}

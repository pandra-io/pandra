//! The skill guide: Pandra's built-in text on when to load skills, the first of the instructions
//! when the instruction sources hold `skill-guide` and the harness does not already say it.

use pandra_harness::Adapter;
use pandra_protocol::AddedSource;

use super::AddedText;

/// The guide's text, as the spec gives it.
const GUIDE: &str = include_str!("guide.md");

/// The guide as one part with no paths, when `sources` hold `skill-guide` and the harness's own
/// instructions do not already guide skill loading; without an adapter the harness is unknown,
/// and the guide is given.
pub(super) fn read(sources: &[AddedSource], adapter: Option<&dyn Adapter>) -> Option<AddedText> {
    let guided = adapter.is_some_and(Adapter::guides_skill_loading);
    (sources.contains(&AddedSource::SkillGuide) && !guided).then(|| {
        AddedText::new(
            AddedSource::SkillGuide,
            Vec::new(),
            vec![GUIDE.trim_end().to_owned()],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::GUIDE;

    /// The guide's text is the block the user guide shows under its section on the skill guide.
    #[test]
    fn the_guide_text_is_the_user_guide_s() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/configure/instructions-and-skills.md"
        );
        let page = std::fs::read_to_string(path).expect("read the page");
        let block = page
            .split("\n## Have the agent load matching skills\n")
            .nth(1)
            .and_then(|rest| rest.split("\n```markdown\n").nth(1))
            .and_then(|rest| rest.split("\n```\n").next())
            .expect("the guide's block");
        assert_eq!(GUIDE, format!("{block}\n"));
    }
}

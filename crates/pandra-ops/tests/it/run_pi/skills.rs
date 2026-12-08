//! Which of a Pi run's reads of a `SKILL.md` it shows as skill loads.

use pandra_protocol::ConversationUpdate;

use super::*;

/// A scenario that reads the skill `review` of the generation and the user's skill `kiwi-check`
/// in `home` with its `read` tool before it answers.
fn reading_skills(home: &Path) -> Scenario {
    let mut scenario = Scenario::pi_answer(ANSWER);
    let prompted = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["command"] == "prompt"))
        .expect("the prompt is answered")
        + 1;
    let user_skill = home.join(".agents/skills/kiwi-check/SKILL.md");
    let reads = [
        ("t1", "${arg:--skill}/review/SKILL.md"),
        ("t2", user_skill.to_str().expect("UTF-8")),
    ]
    .map(|(id, path)| {
        Step::Emit(json!({
            "type": "tool_execution_start",
            "toolCallId": id,
            "toolName": "read",
            "args": {"path": path},
        }))
    });
    scenario.steps.splice(prompted..prompted, reads);
    scenario
}

#[tokio::test]
async fn a_read_of_the_user_s_skills_is_titled_only_with_home() {
    let f = fixture(&Scenario::pi_answer(ANSWER)).await;
    let home = f.temp.path().join("home");
    let user_skill = home.join(".agents/skills/kiwi-check/SKILL.md");
    f.play(&reading_skills(&home));
    let titles = || -> Vec<String> {
        let titles = f
            .recorded()
            .into_iter()
            .filter_map(|event| match event {
                Event::Activity(ConversationUpdate::ToolCall { title, .. }) => Some(title),
                _ => None,
            })
            .collect();
        f.forget_events();
        titles
    };

    f.configure("[defaults]\nskill-sources = [\"home\"]\n");
    let with_home = f.run(request("Review it.")).await;
    let with_home_titles = titles();
    f.configure("");
    let without = f.run(request("Review it.")).await;

    assert_eq!(
        with_home.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(
        without.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    assert_eq!(with_home_titles, ["Skill: review", "Skill: kiwi-check"]);
    assert_eq!(
        titles(),
        [
            "Skill: review".to_owned(),
            format!("read: {}", user_skill.display())
        ]
    );
}

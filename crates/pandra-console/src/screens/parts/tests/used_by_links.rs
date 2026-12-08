//! Links of `Used by` rows: which agent row Enter opens, and how a long user is drawn.

use super::{first_part, open_row_again, selected};
use crate::panes::Focus;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{Sandbox, focus_panel, main_lines, main_lines_at, open_main};

#[test]
fn a_used_by_link_to_an_agent_pulled_by_its_tag_opens_its_tree() {
    use crate::testing::{artifact, block_on, serving};
    let sandbox = Sandbox::new();
    // Another agent, selected before the link is followed.
    sandbox.project("aaa", "");
    // Built elsewhere, so that no local name of this sandbox holds the package.
    let builder = Sandbox::new();
    let (_registry, _server, reference) = serving(&artifact(&builder, "plain", ""));
    block_on(pandra_ops::pull(
        &sandbox.context(),
        pandra_ops::PullRequest {
            reference: reference.clone(),
        },
    ))
    .expect("pull by the tag");
    let identity = reference.trim_end_matches(":1.0.0").to_owned();
    sandbox.config(&format!(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.\"{identity}\"]\ntarget = \"work\"\n"
    ));
    // The other agent selected in its panel, so that the link has to select the pulled one.
    let mut app = sandbox.app(Coloring::On);
    crate::testing::select_row(&mut app, "aaa");
    focus_panel(&mut app, Section::Targets);
    open_main(&mut app);
    open_row_again(&mut app, &format!("Agent {identity}"));
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Agents);
    assert!(
        matches!(
            selected(&app, Section::Agents),
            Some(crate::item::Item::Agent { reference: selected, .. }) if selected == reference
        ),
        "{:?}",
        selected(&app, Section::Agents)
    );
    // The tree finds the revision's readiness: its summary waits for the approval.
    let summary = main_lines(&mut app)[0].clone();
    assert!(
        summary.trim_start().starts_with("Status") && summary.contains("not ready: needs approval"),
        "{summary}"
    );
}

#[test]
fn a_used_by_link_opens_a_default_branch_row() {
    let mut sandbox = Sandbox::new();
    sandbox.project("aaa", "");
    // The default branch's row is spelled as the identity.
    let (identity, _server) = crate::testing::pull_git_agent(&mut sandbox, "2.0.0", "1.0.0");
    sandbox.config(&format!(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.\"{identity}\"]\ntarget = \"work\"\n"
    ));
    let mut app = sandbox.app(Coloring::On);
    crate::testing::select_row(&mut app, "aaa");
    focus_panel(&mut app, Section::Targets);
    open_main(&mut app);
    open_row_again(&mut app, &format!("Agent {identity}"));
    crate::testing::idle(&mut app);
    assert!(
        matches!(
            selected(&app, Section::Agents),
            Some(crate::item::Item::Agent { reference, .. }) if *reference == identity
        ),
        "{:?}",
        selected(&app, Section::Agents)
    );
}

#[test]
fn a_used_by_link_followed_before_its_agent_is_listed_opens_the_installed_revision() {
    let mut sandbox = Sandbox::new();
    sandbox.project("aaa", "");
    let (identity, _server) = crate::testing::serve_git_agent(&mut sandbox, "2.0.0", "1.0.0");
    sandbox.config(&format!(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.\"{identity}\"]\ntarget = \"work\"\n"
    ));
    let mut app = sandbox.app(Coloring::On);
    crate::testing::select_row(&mut app, "aaa");
    // The Agents panel read the list before the agent was pulled, so the link, which the target's
    // pane reads after the pull, waits for the load that opening the panel starts, which lists the
    // default branch's row spelled as the identity.
    crate::testing::pull_default_branch(&sandbox, &identity);
    focus_panel(&mut app, Section::Targets);
    open_main(&mut app);
    open_row_again(&mut app, &format!("Agent {identity}"));
    assert!(
        matches!(
            selected(&app, Section::Agents),
            Some(crate::item::Item::Agent { reference, .. }) if *reference == identity
        ),
        "{:?}",
        selected(&app, Section::Agents)
    );
}

#[test]
fn a_long_user_keeps_its_kind_whole() {
    let sandbox = Sandbox::new();
    let here = sandbox.project("here-a-project-in-a-long-enough-directory", "");
    sandbox.config(&format!(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.\"{}\"]\ntarget = \"work\"\n",
        here.display()
    ));
    let mut app = sandbox.app_in(&here, Coloring::On);
    focus_panel(&mut app, Section::Targets);
    open_main(&mut app);
    let screen = main_lines_at(&mut app, 70, 30);
    let user = screen
        .iter()
        .find(|line| line.trim_start().starts_with("Agent"))
        .unwrap_or_else(|| panic!("no agent row: {screen:#?}"));
    // The path, which keeps its end, is cut; the kind stays.
    assert!(user.starts_with("  Agent  …"), "{user}");
    assert!(
        user.trim_end().ends_with("in-a-long-enough-directory"),
        "{user}"
    );
}

#[test]
fn a_used_by_link_is_underlined() {
    let sandbox = Sandbox::new();
    sandbox.project("own", "");
    sandbox.config(
        "[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[agents.own]\ntarget = \"work\"\n",
    );
    let mut app = first_part(&sandbox, Section::Secrets);
    // Each row: its words, the value in it, and whether Enter on it opens a part.
    let rows = [
        ("Target", "work", true),
        ("Agent", "own", true),
        ("Store", "env", false),
    ];
    for (row, value, link) in rows {
        assert_eq!(
            crate::testing::underlined(&mut app, row, value),
            link,
            "{row}"
        );
    }
}

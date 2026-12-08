use crate::testing::{Sandbox, block_on};
use crate::used_by::{DirectUser, PartRef, UserRef, read_lists, users_of};

fn user(user: UserRef, agents: &[&str]) -> DirectUser {
    following(user, agents, &[])
}

/// `user` with its own `agents` and the `followers` of `defaults.target` it reaches.
fn following(user: UserRef, agents: &[&str], followers: &[&str]) -> DirectUser {
    let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    DirectUser {
        user,
        agents: names(agents),
        followers: names(followers),
        missing: Vec::new(),
    }
}

#[test]
fn a_secrets_users_group_their_agents() {
    let sandbox = Sandbox::new();
    for agent in ["n", "p", "q"] {
        sandbox.project(agent, "");
    }
    // `tok` serves `[mcp.slack]`, which `n`'s server uses, and target `work`, the default,
    // which `p` and `q` follow; `n` has a target of its own.
    sandbox.config(
        "[defaults]\ntarget = \"work\"\n\n[secrets.tok]\nenv = \"TOK\"\n\n[mcp.slack]\ninputs.token = { secret = \"tok\" }\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[targets.other]\nharness = \"claude-code\"\n\n[agents.n]\ntarget = \"other\"\nmcp.slack = \"slack\"\n",
    );
    let lists = block_on(read_lists(&sandbox.context())).expect("the lists");
    assert_eq!(
        users_of(&PartRef::Secret("tok".to_owned()), &lists),
        [
            user(UserRef::Mcp("slack".to_owned()), &["n"]),
            following(UserRef::Target("work".to_owned()), &[], &["p", "q"]),
        ]
    );
    assert_eq!(
        users_of(&PartRef::Target("work".to_owned()), &lists),
        [following(UserRef::Default, &[], &["p", "q"])]
    );
}

#[test]
fn a_target_lists_an_agent_the_store_does_not_hold() {
    let sandbox = Sandbox::new();
    sandbox.project("p", "");
    // A local project's identity is its directory, which the store does not list.
    let project = sandbox.root.path().join("elsewhere");
    std::fs::create_dir(&project).expect("create the project directory");
    let identity = project.display().to_string();
    sandbox.config(&format!(
        "[defaults]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[agents.\"{identity}\"]\ntarget = \"work\"\n"
    ));
    let lists = block_on(read_lists(&sandbox.context())).expect("the lists");
    assert_eq!(
        users_of(&PartRef::Target("work".to_owned()), &lists),
        [
            following(UserRef::Default, &[], &["p"]),
            user(UserRef::Agent(identity), &[]),
        ]
    );
}

#[test]
fn an_agent_named_default_is_a_user_of_its_target() {
    let agent = || user(UserRef::Agent("default".to_owned()), &[]);
    for (row, defaults, users) in [
        ("the default is another target", "other", vec![agent()]),
        (
            "the default is the same target",
            "work",
            vec![user(UserRef::Default, &[]), agent()],
        ),
    ] {
        let sandbox = Sandbox::new();
        sandbox.project("default", "");
        sandbox.config(&format!(
            "[defaults]\ntarget = \"{defaults}\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[targets.other]\nharness = \"claude-code\"\n\n[agents.default]\ntarget = \"work\"\n"
        ));
        let lists = block_on(read_lists(&sandbox.context())).expect("the lists");
        assert_eq!(
            users_of(&PartRef::Target("work".to_owned()), &lists),
            users,
            "{row}"
        );
    }
}

#[test]
fn an_agents_variables_use_a_secret_directly() {
    let sandbox = Sandbox::new();
    sandbox.project("n", "\n[env.TOKEN]\nrequired = true\n");
    sandbox
        .config("[secrets.tok]\nenv = \"TOK\"\n\n[agents.n]\nenv.TOKEN = { secret = \"tok\" }\n");
    let lists = block_on(read_lists(&sandbox.context())).expect("the lists");
    assert_eq!(
        users_of(&PartRef::Secret("tok".to_owned()), &lists),
        [user(UserRef::Variables("n".to_owned()), &[])]
    );
}

#[test]
fn the_lists_keep_the_warnings_of_agent_list() {
    let sandbox = Sandbox::new();
    sandbox.project("n", "");
    let names = sandbox.root.path().join("data/pandra/store/names.json");
    std::fs::write(&names, "not json").expect("damage the names");
    let lists = block_on(read_lists(&sandbox.context())).expect("the lists");
    let records: Vec<Option<&serde_json::Value>> = lists
        .warnings
        .iter()
        .map(|warning| {
            warning
                .details
                .as_ref()
                .and_then(|details| details.get("record"))
        })
        .collect();
    assert_eq!(
        records,
        [Some(&serde_json::json!(names.display().to_string()))]
    );
}

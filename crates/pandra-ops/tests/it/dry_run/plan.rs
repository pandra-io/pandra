//! The plan's values and their origins, and the problems it lists instead of raising.

use std::fs;

use pandra_ops::{PromptChoice, RunRequest, dry_run};
use pandra_protocol::{
    CredentialDelivery, ErrorCode, InstructionsMode, IssueCode, PlannedVar, PolicyPlanDocument,
    PromptSource, ValueOriginKind,
};

use super::{Fixture, config, request};

#[tokio::test]
async fn credentials_stay_home_in_the_plan() {
    // The base URL as the configuration's TOML string holds it, what the plan shows of it, and
    // the text that must not appear.
    let rows = [
        (
            "user information",
            "https://user:secret-pw@gw.example",
            Some("https://gw.example"),
            "secret-pw",
        ),
        // A gateway may carry its token anywhere in a value that does not parse.
        ("does not parse", "gw.example/tok-9c1e", None, "9c1e"),
    ];
    for (name, base, shown, absent) in rows {
        let f = Fixture::new(&config("printf v", base)).await;

        let document = dry_run(&f.cx, request()).await.expect(name);

        let [credential] = document.plan.credentials.as_slice() else {
            panic!("{name}: one credential: {:?}", document.plan.credentials);
        };
        assert_eq!(credential.origin_url.as_deref(), shown, "{name}");
        let text = serde_json::to_string(credential).expect("JSON");
        assert!(!text.contains(absent), "{name}: {text}");
    }
}

#[tokio::test]
async fn plan_reflects_flags_and_file() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;

    let document = dry_run(&f.cx, {
        let mut request = request();
        request.options.model = Some("x".to_owned());
        request
    })
    .await
    .expect("a plan");

    assert_eq!(document.problems, [], "{:?}", document.problems);
    assert_eq!(document.exit_code, 0);
    let plan = &document.plan;
    let model = plan.model.as_ref().expect("a model");
    assert_eq!(model.value, "x");
    assert_eq!(model.origin.kind, ValueOriginKind::Flag);
    assert_eq!(model.origin.key.as_deref(), Some("--model"));
    let target = plan.target.as_ref().expect("a target");
    assert_eq!(target.value, "w");
    assert_eq!(target.origin.kind, ValueOriginKind::Defaults);
    assert_eq!(target.origin.line, Some(2));
    let names: Vec<&str> = plan
        .environment
        .iter()
        .map(|var| match var {
            PlannedVar::Literal { name, .. }
            | PlannedVar::Secret { name, .. }
            | PlannedVar::Inherited { name, .. } => name.as_str(),
        })
        .collect();
    assert_eq!(names, ["ANTHROPIC_BASE_URL", "GW"]);
    let PlannedVar::Literal { origin, .. } = &plan.environment[1] else {
        panic!("GW is a literal");
    };
    assert_eq!(origin.kind, ValueOriginKind::Target);
    let [credential] = plan.credentials.as_slice() else {
        panic!("one credential: {:?}", plan.credentials);
    };
    assert_eq!(credential.variable, "ANTHROPIC_API_KEY");
    assert_eq!(credential.delivery, CredentialDelivery::Proxy);
    assert_eq!(credential.origin_url.as_deref(), Some("https://gw.example"));
    assert_eq!(credential.secret.name, "k");
    assert_eq!(credential.secret.store, "command");
    assert_eq!(plan.harness.version, None);

    let mode = plan
        .instructions_mode
        .as_ref()
        .expect("the agent has instructions");
    assert_eq!(mode.value, InstructionsMode::Append);
    assert_eq!(mode.origin.kind, ValueOriginKind::Default);

    let unconfigured = Fixture::new("").await;
    let document = dry_run(&unconfigured.cx, request()).await.expect("a plan");
    assert_eq!(document.plan.harness.origin.kind, ValueOriginKind::Default);
    assert_eq!(document.plan.target, None);
}

#[tokio::test]
async fn only_the_target_moves_the_credential_origin() {
    // secret-proxy.md: a target's credential goes to "a base URL the target changes"; the
    // agent's layer still reaches the harness, which then sends only the placeholder there.
    let f = Fixture::new("").await;
    let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("the project");
    let file = f.temp.path().join("config.toml");
    fs::write(
        &file,
        format!(
            "{}\n[agents.\"{}\"]\nenv.ANTHROPIC_BASE_URL = \"https://elsewhere.example\"\n",
            config("printf v", "https://gw.example"),
            identity.display()
        ),
    )
    .expect("write the configuration");

    let document = dry_run(&f.cx, request()).await.expect("a plan");

    let [credential] = document.plan.credentials.as_slice() else {
        panic!("one credential: {:?}", document.plan.credentials);
    };
    assert_eq!(credential.origin_url.as_deref(), Some("https://gw.example"));
    let base = document.plan.environment.iter().find_map(|var| match var {
        PlannedVar::Literal { name, origin, .. } if name == "ANTHROPIC_BASE_URL" => {
            Some(origin.kind)
        }
        _ => None,
    });
    assert_eq!(
        base,
        Some(ValueOriginKind::Agent),
        "the harness gets the agent's"
    );
}

/// The plan's prompt source is what the run would send: `none` when nothing is left once empty
/// parts are dropped; `resume_plan_uses_the_record` has a resume's.
#[tokio::test]
async fn prompt_source_follows_what_is_sent() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let definition = f.temp.path().join("reviewer/pandra.toml");
    let plain = fs::read_to_string(&definition).expect("read the definition");
    let with_initial = format!("{plain}\n[prompt]\ntext = \"Review.\\n\"\n");
    let text = |text: &str| PromptChoice::Text(text.to_owned());
    let rows: [(&str, &str, PromptChoice, PromptSource); 4] = [
        (
            "no prompt",
            &plain,
            PromptChoice::Package,
            PromptSource::None,
        ),
        (
            "a prompt",
            &with_initial,
            PromptChoice::Package,
            PromptSource::Package,
        ),
        (
            "an empty --prompt",
            &with_initial,
            text("\n"),
            PromptSource::None,
        ),
        ("a --prompt", &plain, text("hi"), PromptSource::Text),
    ];
    for (name, contents, prompt, expected) in rows {
        fs::write(&definition, contents).expect("write the definition");
        let document = dry_run(
            &f.cx,
            RunRequest {
                prompt,
                ..request()
            },
        )
        .await
        .expect("a plan");
        assert_eq!(document.plan.prompt, expected, "{name}");
    }
}

#[tokio::test]
async fn problems_are_listed_not_raised() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;

    let document = dry_run(&f.cx, {
        let mut request = request();
        request.target = Some("nope".to_owned());
        request.provider = Some("bogus".to_owned());
        request.options.harness_args = vec!["--model".into()];
        request
    })
    .await
    .expect("a plan");
    let codes: Vec<IssueCode> = document.problems.iter().map(|p| p.issue.code).collect();
    assert_eq!(
        codes,
        [
            IssueCode::TargetNotFound,
            IssueCode::ProviderUnsupported,
            IssueCode::HarnessArgsOverlap
        ],
        "the adapter's own checks need no program"
    );

    assert_eq!(
        document.problems[0].remediation[0]
            .command
            .as_deref()
            .unwrap_or_default(),
        format!(
            "pandra --config-file {} config target list",
            f.temp.path().join("config.toml").display()
        )
    );
    assert_eq!(document.exit_code, 1);
    assert_eq!(document.plan.target, None);
}

#[tokio::test]
async fn remote_ref_fails_before_a_plan() {
    let f = Fixture::new("").await;

    let error = dry_run(
        &f.cx,
        RunRequest {
            reference: "ghcr.io/x/y:1".to_owned(),
            ..request()
        },
    )
    .await
    .expect_err("no plan")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::AgentNotFound);
    assert!(
        error
            .remediation
            .iter()
            .any(|step| step.command.as_deref().unwrap_or_default() == "pandra pull ghcr.io/x/y:1"),
        "{:?}",
        error.remediation
    );
}

#[tokio::test]
async fn an_unusable_file_lists_each_problem_with_its_fix() {
    let config = "[targets.w]\nharness = \"claude-code\"\nmodel = 1\n\n[x]\ny = 1\n";
    let f = Fixture::new(config).await;

    let document = dry_run(&f.cx, request()).await.expect("a plan");

    let messages: Vec<&str> = document
        .problems
        .iter()
        .map(|problem| problem.issue.message.as_str())
        .collect();
    assert!(
        messages.iter().any(|m| m.starts_with("config.toml:3: ")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.starts_with("config.toml:5: ")),
        "{messages:?}"
    );
    assert_eq!(document.exit_code, 1);
}

#[tokio::test]
async fn a_literal_credential_comes_with_its_fix() {
    // A file that reads, with a credential its harness's rules refuse as text.
    let config = "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = \"sk-literal\"\n";
    let f = Fixture::new(config).await;

    let document = dry_run(&f.cx, request()).await.expect("a plan");

    // The problem names the key, and the plan never shows the credential's text.
    let messages: Vec<&str> = document
        .problems
        .iter()
        .map(|p| p.issue.message.as_str())
        .collect();
    assert!(
        messages.iter().any(|message| message
            .ends_with(":6: targets.w.env.ANTHROPIC_API_KEY cannot hold a credential as text")),
        "{messages:?}"
    );
    assert!(
        !serde_json::to_string(&document.plan)
            .expect("a document")
            .contains("sk-literal")
    );

    let steps: Vec<&str> = document
        .problems
        .iter()
        .flat_map(|problem| {
            problem
                .remediation
                .iter()
                .map(|step| step.command.as_deref().unwrap_or_default())
        })
        .collect();
    assert!(
        steps
            .iter()
            .any(|step| step.contains(" config secret set w-key --keychain")),
        "{steps:?}"
    );
    assert_eq!(document.exit_code, 1);
}

#[tokio::test]
async fn an_unusable_agents_md_is_a_problem_of_the_plan() {
    let f = Fixture::new("[defaults]\ninstruction-sources = [\"pandra\"]\n").await;
    fs::write(f.temp.path().join("AGENTS.md"), b"Be brief.\n\xc3\x28\n").expect("write AGENTS.md");

    let document = dry_run(&f.cx, request()).await.expect("a plan");

    let problem = document
        .problems
        .iter()
        .find(|problem| problem.issue.code == IssueCode::ConfigurationInvalid)
        .expect("a configuration problem");
    assert!(
        problem.issue.message.contains("AGENTS.md: is not UTF-8"),
        "{}",
        problem.issue.message
    );
    assert_eq!(document.exit_code, 1);
}

/// A host run whose agent has a policy configured says the host does not enforce it; without a
/// policy for the agent, the field is `null`.
#[tokio::test]
async fn a_host_plan_notes_a_policy_it_does_not_enforce() {
    let rows = [
        (
            "[policy] sets a preset",
            "[policy]\nnetwork-preset = \"balanced\"\n",
            Some(PolicyPlanDocument { enforced: false }),
        ),
        ("no policy table", "", None),
        (
            "only another agent's table",
            "[agents.\"ghcr.io/acme/other\".policy]\nallow-hosts = [\"a.test\"]\n",
            None,
        ),
    ];
    for (name, text, expected) in rows {
        let f = Fixture::new(text).await;

        let document = dry_run(&f.cx, request()).await.expect("a plan");

        assert_eq!(document.plan.policy, expected, "{name}");
    }
}

//! Antigravity CLI's own login never reaches a VM: a VM run needs a target credential, whose
//! steps the refusal gives.

use super::*;

/// A VM run on Antigravity CLI without a target credential is refused with
/// `vm_login_unsupported`, whatever the host holds, and its steps, run as printed with their
/// placeholders filled, make a target with a Gemini API key and plan the run with it.
#[tokio::test]
async fn a_vm_run_needs_a_target_credential() {
    let provider = Provider::start(&no_item());
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, &provider, &Scenario::answer("Done."), None).await;
    // A host login, which changes nothing.
    let gemini = f.temp.path().join("home/.gemini");
    fs::create_dir_all(&gemini).expect("agy's folder");
    fs::create_dir_all(gemini.join("antigravity-cli")).expect("agy's folder");
    fs::write(
        gemini.join("antigravity-cli/antigravity-oauth-token"),
        "host-login",
    )
    .expect("a login");
    let config = f.options().config_file.expect("a configuration file");
    let staged = fs::read_to_string(&config).expect("the configuration");
    f.configure(&format!("{staged}\n[secrets.s]\ncommand = \"printf k\"\n"));
    let mut planned = request();
    planned.harness = Some(pandra_protocol::HarnessKind::Antigravity);

    let document = dry_run(&f.context(&[]), planned).await.expect("planned");

    let found = unsupported(&document);
    let messages: Vec<&str> = found.iter().map(|(message, _)| message.as_str()).collect();
    assert_eq!(
        messages,
        [
            "the Antigravity CLI login cannot be used in a VM: Pandra cannot pass a Google sign-in to a guest"
        ]
    );
    let steps = &found[0].1;
    let (code, stderr) = run_filled(&f, &guest, &steps[0]);
    assert_eq!(code, Some(0), "{}: {stderr}", steps[0]);
    let rerun = crate::common::vm::run_step(&f, guest.path(), &steps[1].replace("NAME", "key"));
    let stdout = String::from_utf8_lossy(&rerun.stdout);
    assert!(
        stdout.starts_with("Run plan for"),
        "{}: {stdout}{}",
        steps[1],
        String::from_utf8_lossy(&rerun.stderr)
    );
    let after = dry_run(&f.context(&[]), {
        let mut planned = request();
        planned.target = Some("key".to_owned());
        planned
    })
    .await
    .expect("planned");
    assert_eq!(
        unsupported(&after),
        Vec::new(),
        "the target's run has a login"
    );
}

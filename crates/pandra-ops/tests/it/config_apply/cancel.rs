//! A cancellation during a save, as a console that closes sends it: it stops the save only
//! before its first keychain write, never between its writes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pandra_fs::CancelToken;
use pandra_ops::{
    ApplyMode, ApplyRequest, ConfigChange, Context, ContextOptions, Replace, SecretInput,
    SecretSetRequest, StoreChoice, config_apply,
};
use pandra_protocol::{ErrorCode, Event, LockKind};
use pandra_secrets::SecretValue;

use crate::common::Recorder;
use crate::common::config::ConfigFixture;

use super::{CANARY, name};

/// A keychain that holds nothing, whose first write waits for `go` in `dir` after creating
/// `first` there, and that logs every write's commands to `writes`.
fn pausing_keychain(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let quoted = |name: &str| {
        shlex::try_quote(dir.join(name).to_str().expect("a UTF-8 path"))
            .expect("a quotable path")
            .into_owned()
    };
    let (first, go, writes) = (quoted("first"), quoted("go"), quoted("writes"));
    let script = format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
         find-generic-password) echo 'security: not found' >&2; exit 44 ;;\n\
         -i) cat >> {writes}\n\
             if [ ! -e {first} ]; then : > {first}; while [ ! -e {go} ]; do /bin/sleep 0.01; done; fi\n\
             exit 0 ;;\n\
         esac\n\
         exit 1\n"
    );
    let path = dir.join("security");
    fs::write(&path, script).expect("write the keychain");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it runnable");
    path
}

fn typed_secret(secret: &str) -> ConfigChange {
    ConfigChange::SecretSet(SecretSetRequest {
        name: name(secret),
        store: Some(StoreChoice::Keychain),
        replace: Replace::No,
        input: SecretInput::Given(SecretValue::new(CANARY.to_owned())),
    })
}

fn cancel_cx(
    base: &ConfigFixture,
    keychain: &Path,
    cancel: &CancelToken,
    events: Option<&Arc<Recorder>>,
) -> Context {
    let cx = base
        .cx_in(
            base.path(),
            ContextOptions {
                keychain_program: Some(keychain.to_path_buf()),
                config_file: Some(base.file()),
                ..ContextOptions::default()
            },
            &[],
            None,
        )
        .with_cancel(cancel.clone());
    match events {
        Some(events) => cx.with_events(Arc::<Recorder>::clone(events)),
        None => cx,
    }
}

fn spawn_save(cx: Context, changes: Vec<ConfigChange>) -> JoinHandle<Result<(), ErrorCode>> {
    let request = ApplyRequest {
        changes,
        mode: ApplyMode::Save,
        expected: None,
    };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(config_apply(&cx, request))
            .map(drop)
            .map_err(|error| error.to_error_object().code)
    })
}

fn wait_until(deadline: Instant, done: impl Fn() -> bool, what: &str) {
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_cancel_after_the_first_keychain_write_cuts_nothing() {
    let base = ConfigFixture::new("reviewer");
    base.write_config("");
    let keychain = pausing_keychain(base.path());
    let cancel = CancelToken::new();
    let cx = cancel_cx(&base, &keychain, &cancel, None);
    let save = spawn_save(cx, vec![typed_secret("one"), typed_secret("two")]);

    // Cancelled while the first write runs, as a console that closes cancels its save.
    let deadline = Instant::now() + Duration::from_secs(20);
    wait_until(
        deadline,
        || base.path().join("first").exists(),
        "the first write never ran",
    );
    cancel.cancel();
    fs::write(base.path().join("go"), "").expect("release the first write");

    save.join()
        .expect("the save's thread")
        .expect("saved whole");
    let writes = fs::read_to_string(base.path().join("writes")).expect("the writes");
    assert_eq!(
        writes.matches("add-generic-password").count(),
        2,
        "{writes}"
    );
    let text = base.text();
    assert!(
        text.contains("[secrets.one]") && text.contains("[secrets.two]"),
        "{text}"
    );
}

#[test]
fn a_cancel_while_waiting_for_the_lock_writes_nothing() {
    let base = ConfigFixture::new("reviewer");
    base.write_config("");
    let keychain = pausing_keychain(base.path());
    let deadline = Instant::now() + Duration::from_secs(20);

    // The first save holds the configuration lock while its keychain write waits.
    let holding = spawn_save(
        cancel_cx(&base, &keychain, &CancelToken::new(), None),
        vec![typed_secret("one")],
    );
    wait_until(
        deadline,
        || base.path().join("first").exists(),
        "the first write never ran",
    );
    // The second waits for the lock, and is cancelled meanwhile.
    let cancel = CancelToken::new();
    let events = Arc::new(Recorder::default());
    let waiting = spawn_save(
        cancel_cx(&base, &keychain, &cancel, Some(&events)),
        vec![typed_secret("two")],
    );
    wait_until(
        deadline,
        || {
            events.events().iter().any(|event| {
                matches!(
                    event,
                    Event::LockWait {
                        lock: LockKind::Configuration
                    }
                )
            })
        },
        "the second save never waited for the lock",
    );
    cancel.cancel();
    fs::write(base.path().join("go"), "").expect("release the first write");

    holding
        .join()
        .expect("the first save's thread")
        .expect("the first save");
    assert_eq!(
        waiting.join().expect("the second save's thread"),
        Err(ErrorCode::Interrupted)
    );
    let writes = fs::read_to_string(base.path().join("writes")).expect("the writes");
    assert_eq!(
        writes.matches("add-generic-password").count(),
        1,
        "{writes}"
    );
    let text = base.text();
    assert!(
        text.contains("[secrets.one]") && !text.contains("[secrets.two]"),
        "{text}"
    );
}

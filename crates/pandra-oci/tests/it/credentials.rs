//! Docker's configuration and Pandra's own credential file, read from temporary directories.

use std::ffi::OsString;
use std::fs;
use std::path::Path;

use pandra_fs::EnvVars;
use pandra_oci::{ConfigEntry, CredentialError, CredentialSource, DockerConfig, RegistryHost};
use pandra_test_support::TempDir;

fn env(vars: &[(&str, &Path)]) -> EnvVars {
    EnvVars::from_vars(
        vars.iter()
            .map(|(name, value)| (OsString::from(name), value.as_os_str().to_owned())),
    )
}

fn write_config(home: &Path, json: &str) -> std::path::PathBuf {
    let dir = home.join(".docker");
    fs::create_dir_all(&dir).expect("create .docker");
    let file = dir.join("config.json");
    fs::write(&file, json).expect("write config.json");
    file
}

fn host(text: &str) -> RegistryHost {
    RegistryHost::parse(&format!("oci://{text}")).expect(text)
}

/// The entry for `registry` as `(kind, username, secret)` for a static one, or the helper's name
/// and key.
fn describe(config: &DockerConfig, registry: &str) -> Option<String> {
    match config.entry(&host(registry)).expect(registry)? {
        ConfigEntry::Helper { name, key } => Some(format!("helper {name} {key}")),
        ConfigEntry::Static(credential) => {
            assert_eq!(
                credential.source,
                CredentialSource::DockerAuths {
                    file: config.file().to_owned()
                },
                "{registry}"
            );
            Some(format!(
                "static {:?} {} {}",
                credential.kind,
                credential.username,
                credential.secret.expose()
            ))
        }
    }
}

// base64 of alice:s3cret, padded, and of bob:pw without its padding.
const ALICE: &str = "YWxpY2U6czNjcmV0";
const BOB_UNPADDED: &str = "Ym9iOnB3";

#[test]
fn docker_config_order_and_keys() {
    let temp = TempDir::new();
    let home = temp.path();
    let auths = format!(
        r#""auths":{{"https://quay.io/v2/":{{"auth":"{ALICE}"}},"ecr.example":{{"identitytoken":"rt","username":"<token>"}},"tok.example":{{"registrytoken":"rt2"}},"empty.example":{{}},"https://index.docker.io/v1/":{{"auth":"{BOB_UNPADDED}"}},"plain.example":{{"username":"u","password":"p"}}}}"#
    );
    write_config(
        home,
        &format!(r#"{{"credsStore":"desktop","credHelpers":{{"ghcr.io":"gh"}},{auths}}}"#),
    );
    let config = DockerConfig::load(&env(&[]), home)
        .expect("readable")
        .expect("a file");
    assert_eq!(
        describe(&config, "ghcr.io").as_deref(),
        Some("helper gh ghcr.io")
    );
    assert_eq!(
        describe(&config, "quay.io").as_deref(),
        Some("helper desktop credsStore"),
        "credsStore wins over auths, where Docker leaves empty entries"
    );
    assert!(config.has_creds_store());

    write_config(
        home,
        &format!(r#"{{"credHelpers":{{"ghcr.io":"gh"}},{auths}}}"#),
    );
    let config = DockerConfig::load(&env(&[]), home)
        .expect("readable")
        .expect("a file");
    assert!(!config.has_creds_store());
    let rows: [(&str, Option<&str>); 6] = [
        ("quay.io", Some("static Password alice s3cret")),
        ("ecr.example", Some("static IdentityToken <token> rt")),
        ("tok.example", None),
        ("empty.example", None),
        ("docker.io", Some("static Password bob pw")),
        ("plain.example", Some("static Password u p")),
    ];
    for (registry, expected) in rows {
        assert_eq!(
            describe(&config, registry).as_deref(),
            expected,
            "{registry}"
        );
    }
    // Every key, with a credential or without one: a store may hold an empty entry's.
    let mut hosts = config.hosts();
    hosts.sort();
    assert_eq!(
        hosts,
        [
            "docker.io",
            "ecr.example",
            "empty.example",
            "ghcr.io",
            "plain.example",
            "quay.io",
            "tok.example",
        ]
    );

    // Docker Hub found by host when its exact key is absent.
    write_config(
        home,
        &format!(
            r#"{{"auths":{{"https://registry-1.docker.io/v2/":{{"auth":"{BOB_UNPADDED}"}}}}}}"#
        ),
    );
    let config = DockerConfig::load(&env(&[]), home)
        .expect("readable")
        .expect("a file");
    assert_eq!(
        describe(&config, "docker.io").as_deref(),
        Some("static Password bob pw")
    );
}

#[test]
fn docker_config_errors_and_location() {
    let temp = TempDir::new();
    let home = temp.path().join("home");
    assert!(
        DockerConfig::load(&env(&[]), &home)
            .expect("no file")
            .is_none()
    );

    let file = write_config(&home, r#"{"auths":{"r.example":{"auth":"not base64!"}}}"#);
    let config = DockerConfig::load(&env(&[]), &home)
        .expect("readable")
        .expect("a file");
    match config.entry(&host("r.example")) {
        Err(CredentialError::ConfigInvalid { file: at, reason }) => {
            assert_eq!(at, file);
            assert_eq!(reason, "auth is not base64 user:password");
        }
        other => panic!("{other:?}"),
    }

    // One byte past the bound, with a valid JSON head that a reader cut at the bound would accept.
    let mut big = String::from(r#"{"auths":{},"x":""#);
    let padding = usize::try_from(DockerConfig::MAX_BYTES).expect("fits") + 1 - big.len() - 2;
    big.push_str(&"a".repeat(padding));
    big.push_str("\"}");
    assert_eq!(
        u64::try_from(big.len()).expect("fits"),
        DockerConfig::MAX_BYTES + 1
    );
    write_config(&home, &big);
    assert!(matches!(
        DockerConfig::load(&env(&[]), &home),
        Err(CredentialError::ConfigInvalid { .. })
    ));
    big.remove(big.len() - 3);
    write_config(&home, &big);
    assert!(
        DockerConfig::load(&env(&[]), &home)
            .expect("at the bound")
            .is_some()
    );

    write_config(&home, "not json");
    assert!(matches!(
        DockerConfig::load(&env(&[]), &home),
        Err(CredentialError::ConfigInvalid { .. })
    ));

    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("create");
    fs::write(
        elsewhere.join("config.json"),
        r#"{"credHelpers":{"ghcr.io":"other"}}"#,
    )
    .expect("write");
    let config = DockerConfig::load(&env(&[("DOCKER_CONFIG", &elsewhere)]), &home)
        .expect("DOCKER_CONFIG wins over HOME")
        .expect("a file");
    assert_eq!(config.file(), elsewhere.join("config.json"));
    assert_eq!(
        describe(&config, "ghcr.io").as_deref(),
        Some("helper other ghcr.io")
    );
}

#[tokio::test]
async fn credential_file_round_trip() {
    use std::os::unix::fs::PermissionsExt as _;

    use pandra_fs::{Dirs, LockDir};
    use pandra_oci::{CREDENTIAL_LOCK, CredentialKind, OwnCredentials};
    use pandra_secrets::SecretValue;

    let temp = TempDir::new();
    let dirs = Dirs::from_env(&env(&[("HOME", temp.path())])).expect("dirs");
    let mut locks = LockDir::open(&temp.path().join("locks")).expect("a lock directory");
    let lock = locks.named(CREDENTIAL_LOCK, || {}).await.expect("the lock");
    let own = OwnCredentials::open(&dirs);
    let (ghcr, quay) = (host("ghcr.io"), host("quay.io"));
    assert!(own.lookup(&ghcr).expect("no file").is_none());

    own.set(&lock, &ghcr, "me", &SecretValue::new("tok".to_owned()))
        .expect("stored");
    let credential = own.lookup(&ghcr).expect("readable").expect("an entry");
    assert_eq!(credential.username, "me");
    assert_eq!(credential.secret.expose(), "tok");
    assert_eq!(credential.kind, CredentialKind::Password);
    assert_eq!(credential.source, CredentialSource::PandraFile);
    let mode = fs::metadata(own.path())
        .expect("the file")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        own.hosts().expect("readable"),
        [("ghcr.io".to_owned(), "me".to_owned())]
    );
    let written: serde_json::Value =
        serde_json::from_slice(&fs::read(own.path()).expect("read")).expect("JSON");
    let text = fs::read_to_string(own.path()).expect("read");
    assert!(
        text.trim_start().starts_with("{\n  \"version\": 1,"),
        "{text}"
    );
    assert_eq!(
        written
            .as_object()
            .map(|object| object.keys().cloned().collect::<Vec<_>>()),
        Some(vec!["hosts".to_owned(), "version".to_owned()])
    );

    own.set(&lock, &quay, "other", &SecretValue::new("pw".to_owned()))
        .expect("stored");
    assert!(own.remove(&lock, &ghcr).expect("removed"));
    assert!(!own.remove(&lock, &ghcr).expect("nothing to remove"));
    assert!(own.lookup(&ghcr).expect("readable").is_none());
    assert_eq!(
        own.hosts().expect("readable"),
        [("quay.io".to_owned(), "other".to_owned())]
    );
    assert!(own.remove(&lock, &quay).expect("removed"));
    assert!(
        !own.path().exists(),
        "removing the last login deletes the file"
    );
    assert!(own.lookup(&quay).expect("no file").is_none());
}

#[tokio::test]
async fn a_record_with_unknown_fields_reads_as_without_them() {
    use pandra_fs::{Dirs, LockDir};
    use pandra_oci::{CREDENTIAL_LOCK, OwnCredentials};
    use pandra_secrets::SecretValue;

    let temp = TempDir::new();
    let dirs = Dirs::from_env(&env(&[("HOME", temp.path())])).expect("dirs");
    let mut locks = LockDir::open(&temp.path().join("locks")).expect("a lock directory");
    let lock = locks.named(CREDENTIAL_LOCK, || {}).await.expect("the lock");
    let own = OwnCredentials::open(&dirs);
    let ghcr = host("ghcr.io");
    own.set(&lock, &ghcr, "me", &SecretValue::new("tok".to_owned()))
        .expect("stored");

    pandra_test_support::add_unknown_fields(own.path(), &["", "/hosts/ghcr.io"]);

    let credential = own.lookup(&ghcr).expect("readable").expect("an entry");
    assert_eq!(credential.username, "me");
    assert_eq!(credential.secret.expose(), "tok");
}

/// Pandra's own credential file as an earlier Pandra wrote it, frozen in `tests/records/`, reads.
#[test]
fn an_earlier_credentials_file_reads() {
    use pandra_fs::Dirs;
    use pandra_oci::OwnCredentials;

    let temp = TempDir::new();
    let dirs = Dirs::from_env(&env(&[("HOME", temp.path())])).expect("dirs");
    fs::create_dir_all(dirs.data_dir()).expect("create the data directory");
    let own = OwnCredentials::open(&dirs);
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/records/registry-credentials.json"
        ),
        own.path(),
    )
    .expect("plant the record");

    assert_eq!(
        own.hosts().expect("readable"),
        [
            ("ghcr.io".to_owned(), "me".to_owned()),
            ("quay.io".to_owned(), "other".to_owned())
        ]
    );
    let credential = own
        .lookup(&host("quay.io"))
        .expect("readable")
        .expect("an entry");
    assert_eq!(credential.secret.expose(), "pw");
}

/// Names the home directory the FIFO helper works in.
const FIFO_HOME: &str = "PANDRA_TEST_HOME";

/// With nobody writing to a FIFO at the credential file, a lookup that waited on it would never
/// return, and the helper would never print its line.
#[test]
fn a_fifo_credential_file_is_refused() {
    use pandra_test_support::ChildTest;

    let temp = TempDir::new();
    let mut child = ChildTest::spawn(
        "credentials::fifo_credential_lookup",
        "fifo",
        &[(FIFO_HOME, temp.path().as_os_str())],
    );
    child.wait_line("refused");
}

/// The helper of [`a_fifo_credential_file_is_refused`]: makes the FIFO and looks a login up.
#[test]
#[ignore = "a helper that a_fifo_credential_file_is_refused runs in a child process"]
fn fifo_credential_lookup() {
    use pandra_fs::Dirs;
    use pandra_oci::OwnCredentials;
    use pandra_test_support::CHILD_ENV;

    if std::env::var(CHILD_ENV).as_deref() != Ok("fifo") {
        return;
    }
    let home = std::env::var_os(FIFO_HOME).expect("the helper's home");
    let dirs = Dirs::from_env(&env(&[("HOME", Path::new(&home))])).expect("dirs");
    let own = OwnCredentials::open(&dirs);
    fs::create_dir_all(own.path().parent().expect("the data directory")).expect("create");
    let status = std::process::Command::new("mkfifo")
        .arg(own.path())
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");

    let result = own.lookup(&host("ghcr.io"));
    if matches!(result, Err(CredentialError::Own { .. })) {
        println!("refused");
    } else {
        panic!("{:?}", result.map(|found| found.is_some()));
    }
}

/// A link at the credential file is refused, though it points at a valid credential file.
#[test]
fn a_linked_credential_file_is_refused() {
    use pandra_fs::Dirs;
    use pandra_oci::OwnCredentials;

    let temp = TempDir::new();
    let dirs = Dirs::from_env(&env(&[("HOME", temp.path())])).expect("dirs");
    let own = OwnCredentials::open(&dirs);
    let elsewhere = temp.path().join("elsewhere.json");
    fs::write(
        &elsewhere,
        r#"{"version": 1, "hosts": {"ghcr.io": {"username": "me", "password": "tok"}}}"#,
    )
    .expect("write");
    fs::create_dir_all(own.path().parent().expect("the data directory")).expect("create");
    std::os::unix::fs::symlink(&elsewhere, own.path()).expect("plant a link");

    let result = own.lookup(&host("ghcr.io"));

    assert!(
        matches!(result, Err(CredentialError::Own { .. })),
        "{:?}",
        result.map(|found| found.is_some())
    );
}

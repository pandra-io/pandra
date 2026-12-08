//! Credential helpers and the credential chain, with helper scripts in a temporary directory.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::{CancelToken, Dirs, EnvVars};
use pandra_oci::{
    CredentialChain, CredentialError, CredentialKind, CredentialSource, DescribedLogin,
    RegistryHost, run_helper,
};
use pandra_test_support::TempDir;

const ANSWER: &str = r#"{"ServerURL":"https://index.docker.io/v1/","Username":"me","Secret":"s"}"#;

/// A temporary home with a `bin` directory for helpers and the snapshot helpers run with.
struct Setup {
    temp: TempDir,
    dirs: Dirs,
    env: EnvVars,
}

impl Setup {
    fn new() -> Setup {
        let temp = TempDir::new();
        let home = temp.path().join("home");
        let bin = temp.path().join("bin");
        fs::create_dir_all(&home).expect("create home");
        fs::create_dir_all(&bin).expect("create bin");
        let dirs = Dirs::from_env(&EnvVars::from_vars([(
            OsString::from("HOME"),
            home.as_os_str().to_owned(),
        )]))
        .expect("dirs");
        // No HOME: a helper that saw the test process's own environment would show one.
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let env = EnvVars::from_vars([
            (OsString::from("PATH"), OsString::from(path)),
            (OsString::from("FOO"), OsString::from("bar")),
        ]);
        Setup { temp, dirs, env }
    }

    fn marker(&self) -> PathBuf {
        self.temp.path().join("marker")
    }

    /// Writes `docker-credential-<name>`, which records its arguments, standard input, and two
    /// variables in the marker file, then prints `stdout` and exits with `status`.
    fn helper(&self, name: &str, stdout: &str, status: i32) {
        let path = self
            .temp
            .path()
            .join("bin")
            .join(format!("docker-credential-{name}"));
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{marker}'\ncat >> '{marker}'\necho \"FOO=$FOO HOME=${{HOME-unset}}\" >> '{marker}'\nprintf '%s' '{stdout}'\nexit {status}\n",
            marker = self.marker().display()
        );
        fs::write(&path, script).expect("write the helper");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn docker_config(&self, json: &str) -> PathBuf {
        let dir = self.dirs.home().join(".docker");
        fs::create_dir_all(&dir).expect("create .docker");
        let file = dir.join("config.json");
        fs::write(&file, json).expect("write config.json");
        file
    }

    fn own(&self, json: &str) {
        fs::create_dir_all(self.dirs.data_dir()).expect("create the data directory");
        fs::write(self.dirs.data_dir().join("registry-credentials.json"), json).expect("write");
    }

    fn chain<'a>(&'a self, cancel: &'a CancelToken) -> CredentialChain<'a> {
        CredentialChain {
            env: &self.env,
            dirs: &self.dirs,
            cancel,
        }
    }
}

fn host(text: &str) -> RegistryHost {
    RegistryHost::parse(text).expect(text)
}

#[tokio::test]
async fn helpers_receive_get_and_the_key() {
    let setup = Setup::new();
    setup.helper("fake", ANSWER, 0);
    let config = Path::new("/somewhere/config.json");
    let source = CredentialSource::DockerHelper {
        helper: "docker-credential-fake".to_owned(),
        file: config.to_owned(),
        key: "credsStore".to_owned(),
    };
    let credential = run_helper(
        "fake",
        "https://index.docker.io/v1/",
        (config, "credsStore"),
        source.clone(),
        &setup.env,
        &CancelToken::new(),
    )
    .await
    .expect("an answer")
    .expect("an entry");
    assert_eq!(credential.username, "me");
    assert_eq!(credential.secret.expose(), "s");
    assert_eq!(credential.kind, CredentialKind::Password);
    assert_eq!(credential.source, source);
    assert_eq!(
        fs::read_to_string(setup.marker()).expect("the helper ran"),
        "get\nhttps://index.docker.io/v1/\nFOO=bar HOME=unset\n"
    );

    let missing = run_helper(
        "gone",
        "ghcr.io",
        (config, "ghcr.io"),
        CredentialSource::Anonymous,
        &setup.env,
        &CancelToken::new(),
    )
    .await;
    match missing {
        Err(CredentialError::HelperMissing { helper, file, key }) => {
            assert_eq!(helper, "docker-credential-gone");
            assert_eq!(file, config);
            assert_eq!(key, "ghcr.io");
        }
        other => panic!("{other:?}"),
    }
}

/// The chain's answer as text: the source and user name, `anonymous`, or the error's kind.
async fn resolved(setup: &Setup, registry: &str) -> String {
    let cancel = CancelToken::new();
    match setup.chain(&cancel).resolve(&host(registry)).await {
        Ok(Some(credential)) => format!("{} {}", credential.source, credential.username),
        Ok(None) => "anonymous".to_owned(),
        Err(CredentialError::HelperMissing { key, .. }) => format!("missing {key}"),
        Err(CredentialError::HelperFailed { status, .. }) => format!("failed {status:?}"),
        Err(other) => format!("{other:?}"),
    }
}

#[tokio::test]
async fn chain_stops_at_the_first_source_with_an_entry() {
    let setup = Setup::new();
    setup.helper("fake", ANSWER, 0);
    setup.helper("none", "credentials not found in native keychain\n", 1);
    setup.helper("broken", "", 3);
    setup.own(r#"{"version":1,"hosts":{"ghcr.io":{"username":"own","password":"pw"}}}"#);
    let file = setup.docker_config(
        r#"{"credHelpers":{"ghcr.io":"fake","nf.example":"none","bad.example":"broken"},"auths":{"quay.io":{"username":"dock","password":"pw"}}}"#,
    );
    assert_eq!(resolved(&setup, "ghcr.io").await, "Pandra's file own");
    assert!(
        !setup.marker().exists(),
        "Pandra's own login comes first; no helper ran"
    );
    assert_eq!(resolved(&setup, "quay.io").await, "Docker's auths dock");
    assert_eq!(resolved(&setup, "nf.example").await, "anonymous");
    assert_eq!(resolved(&setup, "bad.example").await, "failed Some(3)");
    assert_eq!(resolved(&setup, "elsewhere.example").await, "anonymous");

    fs::write(
        &file,
        r#"{"credsStore":"gone","auths":{"quay.io":{"username":"dock","password":"pw"}}}"#,
    )
    .expect("rewrite");
    assert_eq!(
        resolved(&setup, "quay.io").await,
        "missing credsStore",
        "a missing helper is an error, never a fall-through to auths"
    );

    setup.own("{ damaged");
    assert!(
        resolved(&setup, "quay.io").await.starts_with("Own"),
        "a damaged login file stops the chain"
    );
}

#[test]
fn describe_runs_no_helper() {
    let setup = Setup::new();
    setup.helper("fake", ANSWER, 0);
    setup.own(r#"{"version":1,"hosts":{"ghcr.io":{"username":"me","password":"pw"}}}"#);
    let file = setup.docker_config(
        r#"{"credsStore":"fake","credHelpers":{"ghcr.io":"fake","gcr.io":"fake"},"auths":{"https://quay.io/v1/":{"username":"dock","password":"pw"}}}"#,
    );
    let cancel = CancelToken::new();
    let described = setup.chain(&cancel).describe().expect("readable");
    let helper = CredentialSource::DockerHelper {
        helper: "docker-credential-fake".to_owned(),
        file: file.clone(),
        key: "gcr.io".to_owned(),
    };
    assert_eq!(
        described.registries,
        vec![
            DescribedLogin {
                host: "ghcr.io".to_owned(),
                source: CredentialSource::PandraFile,
                username: Some("me".to_owned()),
            },
            DescribedLogin {
                host: "gcr.io".to_owned(),
                source: helper,
                username: None,
            },
            DescribedLogin {
                host: "quay.io".to_owned(),
                source: CredentialSource::DockerHelper {
                    helper: "docker-credential-fake".to_owned(),
                    file,
                    key: "credsStore".to_owned(),
                },
                username: None,
            },
        ]
    );
    assert!(described.helpers_not_listed);
    assert!(!setup.marker().exists(), "no helper ran");

    let file = setup
        .docker_config(r#"{"credHelpers":{"https://gcr.io":"fake"},"auths":{"https://quay.io/v1/":{"username":"dock","password":"pw"}}}"#);
    let described = setup.chain(&cancel).describe().expect("readable");
    assert_eq!(
        described.registries[1..],
        [DescribedLogin {
            host: "quay.io".to_owned(),
            source: CredentialSource::DockerAuths { file },
            username: Some("dock".to_owned()),
        }],
        "without credsStore, an auths entry is what a pull uses"
    );
    assert!(!described.helpers_not_listed);
}

#[test]
fn describe_lists_hosts_a_credential_store_holds() {
    let setup = Setup::new();
    setup.helper("fake", ANSWER, 0);
    let cancel = CancelToken::new();

    // Docker Desktop writes an empty `auths` entry for each host its store holds.
    let file = setup.docker_config(r#"{"auths":{"ghcr.io":{}},"credsStore":"fake"}"#);
    let described = setup.chain(&cancel).describe().expect("readable");
    assert_eq!(
        described.registries,
        vec![DescribedLogin {
            host: "ghcr.io".to_owned(),
            source: CredentialSource::DockerHelper {
                helper: "docker-credential-fake".to_owned(),
                file,
                key: "credsStore".to_owned(),
            },
            username: None,
        }]
    );
    assert!(!setup.marker().exists(), "no helper ran");

    // A host both `credHelpers` and an empty `auths` entry name is listed once, with its helper.
    let file = setup.docker_config(
        r#"{"auths":{"gcr.io":{},"ghcr.io":{}},"credHelpers":{"gcr.io":"fake"},"credsStore":"fake"}"#,
    );
    let described = setup.chain(&cancel).describe().expect("readable");
    let listed: Vec<(&str, &str)> = described
        .registries
        .iter()
        .map(|login| match &login.source {
            CredentialSource::DockerHelper { key, .. } => (login.host.as_str(), key.as_str()),
            other => panic!("{}: {other:?}", login.host),
        })
        .collect();
    assert_eq!(
        listed,
        [("gcr.io", "gcr.io"), ("ghcr.io", "credsStore")],
        "{file:?}"
    );
    assert!(!setup.marker().exists(), "no helper ran");

    // Without a store, an empty entry holds nothing.
    setup.docker_config(r#"{"auths":{"ghcr.io":{}}}"#);
    let described = setup.chain(&cancel).describe().expect("readable");
    assert_eq!(described.registries, Vec::new());

    // Each host is looked up by its own keys: a lookup that read every key for every host would
    // not finish these 50,000 empty entries, about 1 MiB, before the test is stopped.
    let many: Vec<String> = (0..50_000)
        .map(|index| format!(r#""h{index}.example":{{}}"#))
        .collect();
    setup.docker_config(&format!(r#"{{"auths":{{{}}}}}"#, many.join(",")));
    let described = setup.chain(&cancel).describe().expect("readable");
    assert_eq!(described.registries, Vec::new());
}

//! A fake OCI registry, packages built from small projects, and contexts with their own data
//! directories, for the tests of pulling, pushing, and running remote agents. It lives beside the
//! tests, as the scripted prompter does.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pandra_fs::Clock;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{BuildOutput, BuildRequest, Context, ContextOptions, LockfileMode, build};
use pandra_package::{OciArtifact, PackageFile, read_package_file};
use pandra_test_support::{
    FakeOciRegistry, HttpRequest, HttpResponse, PlainServer, TempDir, hermetic_env,
};

/// 2026-11-10T12:00:00Z.
pub(crate) const NOW_SECONDS: u64 = 1_794_312_000;

#[derive(Debug)]
pub(crate) struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECONDS)
    }
}

/// A fake OCI registry on loopback HTTP; `wrap` sees each request first and may answer it.
pub(crate) struct Registry {
    pub(crate) registry: FakeOciRegistry,
    pub(crate) server: PlainServer,
}

impl Registry {
    pub(crate) fn new() -> Self {
        Self::wrapped(|_| None)
    }

    pub(crate) fn wrapped(
        wrap: impl Fn(&HttpRequest) -> Option<HttpResponse> + Send + Sync + 'static,
    ) -> Self {
        let registry = FakeOciRegistry::new();
        let inner = registry.handler();
        let server =
            PlainServer::start(move |request| wrap(request).unwrap_or_else(|| inner(request)));
        Self { registry, server }
    }

    /// `127.0.0.1:<port>`.
    pub(crate) fn host(&self) -> String {
        self.server
            .url("")
            .strip_prefix("http://")
            .expect("a plain URL")
            .to_owned()
    }

    /// The requests after the first `skip`, as `METHOD path`.
    pub(crate) fn requests_after(&self, skip: usize) -> Vec<String> {
        self.server
            .requests()
            .iter()
            .skip(skip)
            .map(|request| format!("{} {}", request.method, request.path))
            .collect()
    }

    pub(crate) fn request_count(&self) -> usize {
        self.server.requests().len()
    }
}

/// A home with its own data directory, and the `PATH` of its `bin`.
pub(crate) struct Home {
    pub(crate) temp: TempDir,
}

impl Home {
    pub(crate) fn new() -> Self {
        let temp = TempDir::new();
        fs::create_dir_all(temp.path().join("bin")).expect("bin");
        fs::create_dir_all(temp.path().join("home")).expect("home");
        Self { temp }
    }

    pub(crate) fn path(&self) -> &Path {
        self.temp.path()
    }

    pub(crate) fn vars(&self) -> Vec<(OsString, OsString)> {
        let mut vars = hermetic_env(self.temp.path());
        vars.push(("PATH".into(), self.temp.path().join("bin").into_os_string()));
        vars
    }

    pub(crate) fn context(&self) -> Context {
        self.context_with(ContextOptions::default(), &[])
    }

    pub(crate) fn context_with(&self, options: ContextOptions, extra: &[(&str, &str)]) -> Context {
        ContextBuilder::new(self.temp.path())
            .vars(self.vars())
            .vars(extra.iter().copied())
            .clock(Arc::new(FixedClock))
            .options(options)
            .build()
            .expect("HOME is set")
    }

    /// Pandra's data directory.
    pub(crate) fn data(&self) -> PathBuf {
        self.context().dirs().data_dir().to_owned()
    }
}

/// A project `reviewer` with `version`, a skill `review` whose front matter has `allowed_tools`,
/// `instructions`, and the extra `tables`, under `dir`.
pub(crate) fn project(
    dir: &Path,
    version: Option<&str>,
    allowed_tools: &str,
    instructions: &str,
    tables: &str,
) -> PathBuf {
    let project = dir.join("reviewer");
    fs::create_dir_all(project.join("skills/review")).expect("project");
    fs::write(
        project.join("skills/review/SKILL.md"),
        format!(
            "---\nname: review\ndescription: Reviews code\nallowed-tools: {allowed_tools}\n---\nReview.\n"
        ),
    )
    .expect("SKILL.md");
    fs::write(project.join("instructions.md"), instructions).expect("instructions");
    let version = version.map_or_else(String::new, |version| format!("version = \"{version}\"\n"));
    fs::write(
        project.join("pandra.toml"),
        format!(
            "name = \"reviewer\"\n{version}\n[[instructions]]\npath = \"instructions.md\"\n\n[skills.review]\npath = \"skills/review\"\n{tables}"
        ),
    )
    .expect("pandra.toml");
    project
}

/// The package `project` builds, as an OCI artifact; the build's store is a home of its own.
pub(crate) async fn artifact_of(project: &Path) -> OciArtifact {
    package_file_of(project).await.artifact
}

/// The package file `project` builds, read back; the build's store is a home of its own.
pub(crate) async fn package_file_of(project: &Path) -> PackageFile {
    let builder = Home::new();
    let cx = ContextBuilder::new(project)
        .vars(builder.vars())
        // The project lies outside the builder's home, so its own directory stops the lookup.
        .var(
            "GIT_CEILING_DIRECTORIES",
            project.parent().expect("the project is in a directory"),
        )
        .clock(Arc::new(FixedClock))
        .build()
        .expect("HOME is set");
    let file = builder.path().join("agent.tar");
    build(
        &cx,
        BuildRequest {
            project: None,
            output: BuildOutput::File(file.clone()),
            lockfile: LockfileMode::Update,
        },
    )
    .await
    .expect("the project builds");
    let bytes = fs::read(&file).expect("the package file");
    read_package_file(&bytes, &pandra_package::Limits::default()).expect("a valid package file")
}

/// A simple package whose instructions are `instructions`.
pub(crate) async fn simple(instructions: &str) -> OciArtifact {
    let dir = TempDir::new();
    let project = project(
        dir.path(),
        Some("1.2.0"),
        "Bash(git diff:*)",
        instructions,
        "",
    );
    artifact_of(&project).await
}

/// Writes the record of a root run with the default nested limits, and returns its ID for
/// `PANDRA_RUN_ID`.
pub(crate) fn root_run(home: &Home) -> String {
    root_run_in(&home.context())
}

/// As [`root_run`], in the data directory of `cx`.
pub(crate) fn root_run_in(cx: &Context) -> String {
    use pandra_protocol::RunId;
    use pandra_state::Sessions;
    use pandra_state::testing::run_record;

    let id: RunId = format!("{:032x}", 1).parse().expect("32 hex digits");
    Sessions::open(cx.dirs())
        .expect("sessions")
        .write_run(&run_record(id))
        .expect("write the record");
    id.to_string()
}

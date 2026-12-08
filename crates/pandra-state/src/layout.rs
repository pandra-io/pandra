//! Where the store's and the sessions' files are under the data directory.

use std::path::{Path, PathBuf};

use pandra_package::Digest;
use pandra_protocol::{QuestId, RunId, SessionId};

use crate::{DiskId, EnvironmentId, WorkspaceOwner};

/// The permissions of the data directory and the directories Pandra creates in it: the owner's
/// only.
pub(crate) const DIR_MODE: u32 = 0o700;

/// The paths under one data directory.
#[derive(Debug)]
pub(crate) struct Layout {
    data: PathBuf,
}

impl Layout {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            data: data_dir.to_path_buf(),
        }
    }

    /// The data directory itself.
    pub(crate) fn data(&self) -> &Path {
        &self.data
    }

    /// The directory of the unpacked packages, one per digest, named by its hex digits.
    pub(crate) fn packages(&self) -> PathBuf {
        self.data.join("store").join("packages").join("sha256")
    }

    /// The directory of the package with `digest`.
    pub(crate) fn package(&self, digest: &Digest) -> PathBuf {
        self.packages().join(digest.hex())
    }

    /// The record of the local names.
    pub(crate) fn names(&self) -> PathBuf {
        self.data.join("store").join("names.json")
    }

    /// The records of remote identities, which arrive with registries.
    pub(crate) fn references(&self) -> PathBuf {
        self.data.join("store").join("references")
    }

    /// The reference record of the identity whose kind key hashes to `key_hash`.
    pub(crate) fn reference_record(&self, key_hash: &str) -> PathBuf {
        self.references().join(format!("{key_hash}.json"))
    }

    /// The approval records of remote sources.
    pub(crate) fn approval_sources(&self) -> PathBuf {
        self.data.join("approvals").join("sources")
    }

    /// The approval record of the source whose kind key hashes to `key_hash`.
    pub(crate) fn approval_source(&self, key_hash: &str) -> PathBuf {
        self.approval_sources().join(format!("{key_hash}.json"))
    }

    /// The approval records of package digests.
    pub(crate) fn approval_digests(&self) -> PathBuf {
        self.data.join("approvals").join("digests")
    }

    /// The approval record of `digest`.
    pub(crate) fn approval_digest(&self, digest: &Digest) -> PathBuf {
        self.approval_digests()
            .join(format!("{}.json", digest.hex()))
    }

    /// The lock files.
    pub(crate) fn locks(&self) -> PathBuf {
        self.data.join("locks")
    }

    /// The lock file of the session `id`.
    pub(crate) fn session_lock(&self, id: &SessionId) -> PathBuf {
        self.locks().join(format!("session-{id}.lock"))
    }

    /// The lock file of the quest `id`, held by the process that carries the quest out.
    pub(crate) fn quest_lock(&self, id: &QuestId) -> PathBuf {
        self.locks().join(format!("quest-{id}.lock"))
    }

    /// The lock file of the harness home of the session `id`.
    pub(crate) fn home_lock(&self, id: &SessionId) -> PathBuf {
        self.locks().join(format!("home-{id}.lock"))
    }

    /// Packages being staged or removed. It is in the data directory so that a rename into or
    /// out of the store never crosses a file system.
    pub(crate) fn tmp(&self) -> PathBuf {
        self.data.join("tmp")
    }

    /// The private directory of the run `id`'s launch, which holds files the harness reads at
    /// its start. It is in `tmp/`, where nothing else looks, since it lives only as long as the
    /// run.
    pub(crate) fn launch(&self, id: &RunId) -> PathBuf {
        self.tmp().join(format!("launch-{id}"))
    }

    /// The directories of the session records, one per session ID.
    pub(crate) fn sessions(&self) -> PathBuf {
        self.data.join("sessions")
    }

    /// The directory of the session `id`, which holds its record.
    pub(crate) fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.sessions().join(id.to_string())
    }

    /// The files the run `run` keeps in the directory of the session `session`.
    pub(crate) fn run_files(&self, session: &SessionId, run: &RunId) -> PathBuf {
        self.session_dir(session).join("runs").join(run.to_string())
    }

    /// The preload text the session `id` keeps beside its record.
    pub(crate) fn session_preload(&self, id: &SessionId) -> PathBuf {
        self.session_dir(id).join("preload.md")
    }

    /// The record of the session `id`.
    pub(crate) fn session_record(&self, id: &SessionId) -> PathBuf {
        self.session_dir(id).join("session.json")
    }

    /// The directories of the quests, one per quest ID.
    pub(crate) fn quests(&self) -> PathBuf {
        self.data.join("quests")
    }

    /// The directory of the quest `id`, which holds its record and the files its owner appends.
    pub(crate) fn quest_dir(&self, id: &QuestId) -> PathBuf {
        self.quests().join(id.to_string())
    }

    /// The record of the quest `id`.
    pub(crate) fn quest_record(&self, id: &QuestId) -> PathBuf {
        self.quest_dir(id).join("quest.json")
    }

    /// The run records, one file per run ID.
    pub(crate) fn runs(&self) -> PathBuf {
        self.data.join("run")
    }

    /// The record of the run `id`.
    pub(crate) fn run_record(&self, id: &RunId) -> PathBuf {
        self.runs().join(format!("{id}.json"))
    }

    /// The control sockets of the running owners.
    pub(crate) fn sockets(&self) -> PathBuf {
        self.runs().join("sock")
    }

    /// The generated workspaces, one per owner, a session or a quest, named by its short ID.
    pub(crate) fn workspaces(&self) -> PathBuf {
        self.data.join("workspaces")
    }

    /// The generated workspace of `owner`.
    pub(crate) fn generated_workspace(&self, owner: &WorkspaceOwner) -> PathBuf {
        self.workspaces().join(owner.short())
    }

    /// The agent environments, one directory per [`EnvironmentId`], named by it.
    pub(crate) fn environments(&self) -> PathBuf {
        self.data.join("environments").join("agents")
    }

    /// The directory of the agent environment `id`.
    pub(crate) fn environment(&self, id: &EnvironmentId) -> PathBuf {
        self.environments().join(id.as_str())
    }

    /// The asset generations of the agent environment `id`, one directory per tree digest, named
    /// by its hex digits.
    pub(crate) fn generations(&self, id: &EnvironmentId) -> PathBuf {
        self.environment(id).join("generations")
    }

    /// The directory of the generation with `digest` of the agent environment `id`.
    pub(crate) fn generation(&self, id: &EnvironmentId, digest: &Digest) -> PathBuf {
        self.generations(id).join(digest.hex())
    }

    /// The harness homes, one per session, named by its ID.
    pub(crate) fn homes(&self) -> PathBuf {
        self.data.join("environments").join("homes")
    }

    /// The harness home of the session `id`.
    pub(crate) fn home(&self, id: &SessionId) -> PathBuf {
        self.homes().join(id.to_string())
    }

    /// The VM backend's parts.
    fn vm(&self) -> PathBuf {
        self.data.join("vm")
    }

    /// The kernels, one directory per pinned version and manifest digest.
    pub(crate) fn vm_kernels(&self) -> PathBuf {
        self.vm().join("kernel")
    }

    /// The directory of the kernel `version` whose pinned manifest has `digest`, named by the
    /// version and the digest's first 12 hexadecimal digits; it holds `Image`.
    pub(crate) fn vm_kernel(&self, version: &str, digest: &Digest) -> PathBuf {
        self.vm_kernels()
            .join(crate::vm::kernel_name(version, digest))
    }

    /// The RAM disks, one directory per guest key.
    pub(crate) fn vm_guests(&self) -> PathBuf {
        self.vm().join("guest")
    }

    /// The directory of the guest whose key is `key`; it holds `initrd`.
    pub(crate) fn vm_guest(&self, key: &Digest) -> PathBuf {
        self.vm_guests().join(key.hex())
    }

    /// The unpacked images, one directory per manifest digest and writer version.
    pub(crate) fn vm_images(&self) -> PathBuf {
        self.vm().join("images")
    }

    /// The directory of the image with `manifest` unpacked by the writer version `writer`; it
    /// holds `disk.img` and `image.json`.
    pub(crate) fn vm_image(&self, manifest: &Digest, writer: u32) -> PathBuf {
        self.vm_images()
            .join(format!("{}-w{writer}", manifest.hex()))
    }

    /// The reference records of the unpacked images.
    pub(crate) fn vm_image_references(&self) -> PathBuf {
        self.vm_images().join("refs")
    }

    /// The reference record of the reference whose text hashes to `key`.
    pub(crate) fn vm_image_reference(&self, key: &str) -> PathBuf {
        self.vm_image_references().join(format!("{key}.json"))
    }

    /// The disks, one directory per disk ID.
    pub(crate) fn vm_disks(&self) -> PathBuf {
        self.vm().join("disks")
    }

    /// The directory of the disk `id`; it holds `disk.img` and the disk's `policy.json`.
    pub(crate) fn vm_disk(&self, id: &DiskId) -> PathBuf {
        self.vm_disks().join(id.as_str())
    }
}

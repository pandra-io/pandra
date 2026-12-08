//! A VM session's disk: cloned from the image when the session is created, and named in its
//! record from the record's first write.

use pandra_state::{SessionVm, Sessions, UnpackedImage, VmStore, VmStoreError};

use super::plan::VmPlan;
use crate::context::failpoint::{self, Failpoint};
use crate::run::Run;
use crate::run::headless::new_session;
use crate::run::prepare::PreparedRun;
use crate::{Context, OpError};
use pandra_protocol::SessionId;

/// Clones a new session's disk from `image`, which `plan` names.
///
/// # Errors
///
/// `vm_disk_clone_unsupported` when the data directory's volume cannot clone files, and
/// `io_error`.
pub(crate) fn create_session_disk(
    cx: &Context,
    plan: &VmPlan,
    image: &UnpackedImage,
) -> Result<SessionVm, OpError> {
    let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
    if failpoint::fails(cx, Failpoint::DiskCloneUnsupported) {
        return Err(VmStoreError::CloneUnsupported {
            path: cx.dirs().data_dir().to_path_buf(),
        }
        .into());
    }
    let disk = store.create_disk(image)?;
    Ok(SessionVm {
        disk,
        image: plan
            .image
            .as_ref()
            .map_or_else(|| image.manifest.to_string(), |image| image.value.clone()),
        image_digest: image.manifest,
        image_env: image.facts.env.clone(),
    })
}

/// Creates the new session of `prepared` in `run`, with its disk for a VM plan, cloned right
/// before the record's first write and removed again when the session's creation fails before
/// its record names the disk.
///
/// # Errors
///
/// The errors of [`create_session_disk`] and of creating the session.
pub(crate) async fn create_vm_session(
    cx: &Context,
    run: &mut Run,
    prepared: &PreparedRun<'_>,
) -> Result<SessionId, OpError> {
    let mut new = new_session(cx, prepared)?;
    let vm = prepared.plan.backend.vm().zip(prepared.vm.as_ref());
    let Some((plan, ready)) = vm else {
        return run.create_session(cx, new).await;
    };
    let image = ready
        .image
        .as_ref()
        .expect("a new VM session's parts hold its image");
    let disk = create_session_disk(cx, plan, image)?;
    let id = disk.disk.clone();
    let session = new.id;
    new.vm = Some(disk);
    match run.create_session(cx, new).await {
        Ok(session) => Ok(session),
        Err(error) => {
            // Only while no record names the disk: a written record owns it, and the session's
            // removal removes both. Best effort: a prune removes a disk nothing names otherwise.
            let unnamed = Sessions::open(cx.dirs())
                .and_then(|sessions| sessions.read(&session))
                .is_ok_and(|record| record.is_none());
            if unnamed {
                let _ = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION).remove_disk(&id);
            }
            Err(error)
        }
    }
}

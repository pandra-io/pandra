//! The machine's delegate, which records why the machine stopped, so a guest that powered off and
//! a machine that failed are told apart.

use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{AnyThread as _, DefinedClass as _, define_class, msg_send};
use objc2_foundation::{NSError, NSObjectProtocol};
use objc2_virtualization::{VZVirtualMachine, VZVirtualMachineDelegate};
use tokio::sync::watch;

use crate::error::StopReason;

/// Where the first stop's reason is recorded.
pub(crate) type StopRecord = Arc<watch::Sender<Option<StopReason>>>;

/// Records `reason` unless a stop is already recorded.
pub(crate) fn record_stop(record: &watch::Sender<Option<StopReason>>, reason: StopReason) {
    record.send_if_modified(|recorded| {
        if recorded.is_some() {
            return false;
        }
        *recorded = Some(reason);
        true
    });
}

/// A framework error as `<description> (<domain> <code>)`.
pub(crate) fn error_message(error: &NSError) -> String {
    format!(
        "{} ({} {})",
        error.localizedDescription(),
        error.domain(),
        error.code()
    )
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the delegate overrides no method of
    // it; the delegate's methods take what the protocol declares.
    #[unsafe(super(NSObject))]
    #[name = "PandraVmDelegate"]
    #[ivars = StopRecord]
    pub(crate) struct VmDelegate;

    unsafe impl NSObjectProtocol for VmDelegate {}

    unsafe impl VZVirtualMachineDelegate for VmDelegate {
        #[unsafe(method(guestDidStopVirtualMachine:))]
        fn guest_did_stop(&self, _machine: &VZVirtualMachine) {
            record_stop(self.ivars(), StopReason::GuestStopped);
        }

        #[unsafe(method(virtualMachine:didStopWithError:))]
        fn did_stop_with_error(&self, _machine: &VZVirtualMachine, error: &NSError) {
            record_stop(
                self.ivars(),
                StopReason::Failed {
                    message: error_message(error),
                },
            );
        }
    }
);

impl VmDelegate {
    /// A delegate that records into `record`.
    #[expect(
        unsafe_code,
        reason = "NSObject's init, which the delegate does not override"
    )]
    pub(crate) fn new(record: StopRecord) -> Retained<Self> {
        let this = Self::alloc().set_ivars(record);
        // SAFETY: `init` is NSObject's designated initializer, and the ivars are set.
        unsafe { msg_send![super(this), init] }
    }
}

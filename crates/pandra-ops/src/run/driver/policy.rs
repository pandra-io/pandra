//! The policy calls of a VM with a network while the harness waits for a prompt.

use super::{Controller, next_policy};
use crate::Context;
use crate::policy::answer_policy_call;
use crate::run::Run;

impl Controller {
    /// Answers each policy call with [`answer_policy_call`] and never resolves: pending without a
    /// policy, or once nobody can send. A call is received and answered within one poll, so
    /// dropping the future loses none.
    pub(crate) async fn serve_policy(&mut self, cx: &Context, run: &mut Run) {
        loop {
            match next_policy(self.policy.as_mut()).await {
                Some(call) => answer_policy_call(cx, run, call),
                None => self.policy = None,
            }
        }
    }
}

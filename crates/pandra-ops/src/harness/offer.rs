//! The question a run asks when no installation of its harness exists, and the installation
//! that follows a yes.

use pandra_harness::managed::{Expected, ReleaseVersion};
use pandra_protocol::{ErrorCode, HarnessKind};

use super::install::{Installed, install_newest, round_mb};
use crate::prompt::{Answer, ConfirmDefault, PromptError, Question};
use crate::run::installation::InstallConsent;
use crate::{Confirmations, Context, Interaction, OpError};

/// What the run-time question came to.
#[derive(Debug)]
pub(crate) enum Offer {
    /// The newest release is installed.
    Installed(Installed),
    /// Nobody said yes.
    Declined,
}

/// When an installation the user agrees to happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallWhen {
    /// At once, as a run installs its harness.
    Now,
    /// Once `config setup` has written the file.
    AfterSetup,
    /// Once the save of a new target's questions has written the file.
    AfterSave,
}

/// The answer to [`ask_install`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallAnswer {
    Yes,
    No,
    /// Escape: back to the question before.
    Back,
}

/// Asks whether to install `newest`, the newest stable release [`newest_stable`](super::install::newest_stable) found, showing
/// its size, now or after the setup. It installs nothing; a prompter that cannot ask answers no.
///
/// # Errors
///
/// `interrupted` when the question is cancelled, and the prompter's other errors.
pub(crate) fn ask_install(
    cx: &Context,
    harness: HarnessKind,
    (version, expected): &(ReleaseVersion, Expected),
    when: InstallWhen,
) -> Result<InstallAnswer, OpError> {
    let about = expected
        .size
        .map_or_else(String::new, |size| format!(", about {} MB", round_mb(size)));
    let message = match when {
        InstallWhen::Now => format!(
            "{} is not installed.\nInstall the latest ({}{about}) now?",
            harness.as_str(),
            version.as_str(),
        ),
        InstallWhen::AfterSetup => format!(
            "Install the latest ({}{about}) after the setup?",
            version.as_str()
        ),
        InstallWhen::AfterSave => format!(
            "Install the latest ({}{about}) after the save?",
            version.as_str()
        ),
    };
    // Enter accepts the install offer.
    let question = Question::Confirm {
        message,
        default: ConfirmDefault::Yes,
    };
    match cx.prompter().ask(&question) {
        Ok(Answer::Yes) => Ok(InstallAnswer::Yes),
        Ok(Answer::Back) => Ok(InstallAnswer::Back),
        Ok(Answer::Cancelled) => Err(OpError::new(
            ErrorCode::Interrupted,
            "nothing was installed",
        )),
        Ok(_) | Err(PromptError::NotInteractive) => Ok(InstallAnswer::No),
        Err(error) => Err(error.into()),
    }
}

/// The question a run asks when nothing is installed: installs `newest`, the newest stable
/// release [`newest_stable`](super::install::newest_stable) found with what its manifest says (the question shows its size),
/// after a yes, or at once under `--yes` or when
/// the person already picked it to install (`consent` [`InstallConsent::Given`]).
pub(crate) async fn offer_install(
    cx: &Context,
    harness: HarnessKind,
    newest: (ReleaseVersion, Expected),
    consent: InstallConsent,
) -> Result<Offer, OpError> {
    if cx.confirmations() != Confirmations::AssumeYes && consent != InstallConsent::Given {
        match ask_install(cx, harness, &newest, InstallWhen::Now)? {
            InstallAnswer::Yes => {}
            InstallAnswer::No => return Ok(Offer::Declined),
            InstallAnswer::Back => {
                return Err(OpError::new(
                    ErrorCode::Interrupted,
                    "nothing was installed",
                ));
            }
        }
    }
    Ok(Offer::Installed(
        install_newest(cx, harness, &newest, None).await?,
    ))
}

/// Whether a run may ask the install question: on a terminal, or with `--yes`.
pub(crate) fn may_offer(cx: &Context) -> bool {
    cx.confirmations() == Confirmations::AssumeYes || cx.interaction() == Interaction::Terminal
}

#[cfg(test)]
mod tests {
    use pandra_test_support::{FakeRelease, FakeReleaseServer, TempDir, hermetic_env};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::ContextOptions;
    use crate::harness::newest_stable;
    use crate::prompt::Prompter;
    use crate::testing::{ContextBuilder, version_fixture};

    /// Answers every question with one answer and keeps the questions.
    #[derive(Debug)]
    struct Recording {
        answer: Answer,
        asked: Mutex<Vec<String>>,
    }

    impl Prompter for Recording {
        fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
            if let Question::Confirm { message, .. } = question {
                self.asked.lock().expect("lock").push(message.clone());
            }
            Ok(self.answer.clone())
        }
    }

    fn context(temp: &TempDir, server: &FakeReleaseServer, options: ContextOptions) -> Context {
        ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .var("SSL_CERT_FILE", server.ca_file())
            .options(ContextOptions {
                no_config: true,
                harness_releases_base: Some(server.base_url()),
                ..options
            })
            .build()
            .expect("HOME is set")
    }

    fn server() -> FakeReleaseServer {
        FakeReleaseServer::start(
            "2.1.311",
            vec![FakeRelease::everywhere(
                "2.1.311",
                version_fixture("2.1.311 (Claude Code)\n"),
            )],
        )
    }

    #[tokio::test]
    async fn offer_asks_then_installs() {
        // Yes: the spec's question, then the install.
        let temp = TempDir::new();
        let server = server();
        let prompter = Arc::new(Recording {
            answer: Answer::Yes,
            asked: Mutex::default(),
        });
        // A version fixture, read in place of a program that a busy machine starts too late.
        let options = ContextOptions {
            harness_version_probe_files: true,
            ..ContextOptions::default()
        };
        let cx = context(&temp, &server, options).with_prompter(Arc::<Recording>::clone(&prompter));
        let offer = offer_install(
            &cx,
            HarnessKind::ClaudeCode,
            newest_stable(&cx, HarnessKind::ClaudeCode, None)
                .await
                .expect("the newest"),
            InstallConsent::Ask,
        )
        .await
        .expect("an offer");
        assert!(matches!(offer, Offer::Installed(_)), "{offer:?}");
        assert_eq!(
            *prompter.asked.lock().expect("lock"),
            ["claude-code is not installed.\nInstall the latest (2.1.311, about 0 MB) now?"]
        );

        // No: nothing is downloaded but the pointer and the manifest.
        let temp = TempDir::new();
        let server = self::server();
        let cx =
            context(&temp, &server, ContextOptions::default()).with_prompter(Arc::new(Recording {
                answer: Answer::No,
                asked: Mutex::default(),
            }));
        let offer = offer_install(
            &cx,
            HarnessKind::ClaudeCode,
            newest_stable(&cx, HarnessKind::ClaudeCode, None)
                .await
                .expect("the newest"),
            InstallConsent::Ask,
        )
        .await
        .expect("an offer");
        assert!(matches!(offer, Offer::Declined), "{offer:?}");
        assert_eq!(server.requests(), ["stable", "2.1.311/manifest.json"]);

        // Cancelled: the run ends, and nothing is downloaded but the pointer and the manifest.
        let temp = TempDir::new();
        let server = self::server();
        let cx =
            context(&temp, &server, ContextOptions::default()).with_prompter(Arc::new(Recording {
                answer: Answer::Cancelled,
                asked: Mutex::default(),
            }));
        let newest = newest_stable(&cx, HarnessKind::ClaudeCode, None)
            .await
            .expect("the newest");
        let error = offer_install(&cx, HarnessKind::ClaudeCode, newest, InstallConsent::Ask)
            .await
            .map(|_| ())
            .expect_err("cancelled");
        assert_eq!(error.code(), ErrorCode::Interrupted);
        assert_eq!(server.requests(), ["stable", "2.1.311/manifest.json"]);

        // `--yes`: no question.
        let temp = TempDir::new();
        let server = self::server();
        let prompter = Arc::new(Recording {
            answer: Answer::No,
            asked: Mutex::default(),
        });
        let options = ContextOptions {
            confirmations: Confirmations::AssumeYes,
            harness_version_probe_files: true,
            ..ContextOptions::default()
        };
        let cx = context(&temp, &server, options).with_prompter(Arc::<Recording>::clone(&prompter));
        let offer = offer_install(
            &cx,
            HarnessKind::ClaudeCode,
            newest_stable(&cx, HarnessKind::ClaudeCode, None)
                .await
                .expect("the newest"),
            InstallConsent::Ask,
        )
        .await
        .expect("an offer");
        assert!(matches!(offer, Offer::Installed(_)), "{offer:?}");
        assert!(
            prompter.asked.lock().expect("lock").is_empty(),
            "nothing asked"
        );
    }
}

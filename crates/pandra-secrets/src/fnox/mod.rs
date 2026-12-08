//! The stores Pandra reads through its pinned fnox: 1Password, Bitwarden, and AWS Secrets
//! Manager. fnox is downloaded and verified by Pandra itself and runs with a configuration of one
//! provider and one secret per call, so it never reads the user's own fnox files.

pub(crate) mod install;
pub(crate) mod pin;
pub(crate) mod run;
pub(crate) mod stores;

use crate::source::StoreKind;

/// The stores read through the pinned tool; host and keychain sources never enter the runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FnoxStore {
    /// 1Password, through `op`.
    OnePassword,
    /// Bitwarden, through `bw`.
    Bitwarden,
    /// AWS Secrets Manager.
    Aws,
}

impl FnoxStore {
    /// The store of `kind`, when Pandra reads it through the pinned tool.
    pub(crate) fn of(kind: StoreKind) -> Option<Self> {
        match kind {
            StoreKind::OnePassword => Some(Self::OnePassword),
            StoreKind::Bitwarden => Some(Self::Bitwarden),
            StoreKind::AwsSecretsManager => Some(Self::Aws),
            StoreKind::Keychain | StoreKind::Env | StoreKind::File | StoreKind::Command => None,
        }
    }

    /// The store kind for errors and the child's environment allowlist.
    pub(crate) fn kind(self) -> StoreKind {
        match self {
            Self::OnePassword => StoreKind::OnePassword,
            Self::Bitwarden => StoreKind::Bitwarden,
            Self::Aws => StoreKind::AwsSecretsManager,
        }
    }
}

/// How an error names the tool behind a store: the user never reads "fnox".
pub(crate) fn fnox_tool_name(kind: FnoxStore) -> &'static str {
    match kind {
        FnoxStore::OnePassword => "the tool that reads 1Password",
        FnoxStore::Bitwarden => "the tool that reads Bitwarden",
        FnoxStore::Aws => "the tool that reads AWS Secrets Manager",
    }
}

/// The message of a fnox report: the line marked `×` and the `│` lines that continue it, joined
/// with spaces and without the markers. The diagnostic code, help, and URL lines, which name fnox,
/// are dropped. Without a marked line (a crash, or a timeout's cut tail), the lines that do not
/// name fnox are kept, joined with spaces.
pub(crate) fn report_message(stderr: &str) -> String {
    let mut lines = stderr.lines().map(str::trim_start);
    let Some(first) = lines.by_ref().find_map(|line| line.strip_prefix("× ")) else {
        return stderr
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.contains("fnox"))
            .collect::<Vec<_>>()
            .join(" ");
    };
    let mut message = first.trim_end().to_owned();
    for line in lines.map_while(|line| line.strip_prefix("│ ")) {
        message.push(' ');
        message.push_str(line.trim());
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_message_rows() {
        let report = "Error: fnox::provider::cli_failed (https://fnox.jdx.dev/providers/1password)\n\n  \
                      \u{d7} 1Password: command failed: could not read secret 'op://Private/not signed\n  \
                      \u{2502} in/token': invalid secret reference\n  help: Check your 1Password configuration\n";
        assert_eq!(
            report_message(report),
            "1Password: command failed: could not read secret 'op://Private/not signed in/token': invalid secret reference"
        );
        let unmarked = "thread 'main' panicked at fnox/src/main.rs:1:1:\nconnection reset\n";
        assert_eq!(report_message(unmarked), "connection reset");
    }
}

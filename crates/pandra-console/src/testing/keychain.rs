//! A fake `security` keychain for the console's tests.

use std::fs;
use std::path::{Path, PathBuf};

/// A fake `security` keychain that finds no item and keeps the standard input of each write in
/// its directory, holding a write while the file `hold` exists there.
pub(crate) struct Keychain {
    dir: PathBuf,
}

/// The fake keychain: `find-generic-password` finds nothing, and `-i` keeps its input as
/// `write-N`, waiting first, while `hold` exists, for `release`.
const KEYCHAIN: &str = r#"#!/bin/sh
# The sandbox's `PATH` holds only its own programs.
PATH=/usr/bin:/bin
dir=$(dirname "$0")
case "$1" in
  find-generic-password) [ -e "$dir/held-$5" ] && exit 0; exit 44 ;;
  -i)
    n=$(ls "$dir" | grep -c '^write-')
    cat > "$dir/input-$n"
    if [ -e "$dir/hold" ]; then
      : > "$dir/holding"
      while [ ! -e "$dir/release" ]; do sleep 0.02; done
      rm -f "$dir/hold"
    fi
    mv "$dir/input-$n" "$dir/write-$n"
    exit 0 ;;
esac
exit 1
"#;

impl Keychain {
    /// Installs the fake keychain in the new directory `dir`; returns it and its program.
    pub(super) fn install(dir: &Path) -> (Self, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;

        fs::create_dir(dir).expect("create the keychain's directory");
        let program = dir.join("security");
        fs::write(&program, KEYCHAIN).expect("write the fake keychain");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
            .expect("make the fake keychain executable");
        (
            Self {
                dir: dir.to_owned(),
            },
            program,
        )
    }

    /// The standard input of each write that ended, in order.
    pub(crate) fn writes(&self) -> Vec<String> {
        let mut writes = Vec::new();
        while let Ok(write) = fs::read_to_string(self.dir.join(format!("write-{}", writes.len()))) {
            writes.push(write);
        }
        writes
    }

    /// Has the keychain hold an item for `account`, which it finds from then on.
    pub(crate) fn holding_item(&self, account: &str) {
        fs::write(self.dir.join(format!("held-{account}")), "").expect("hold an item");
    }

    /// Holds the next write until [`Keychain::release`].
    pub(crate) fn hold(&self) {
        fs::write(self.dir.join("hold"), "").expect("hold the keychain");
    }

    /// Whether a held write has started.
    pub(crate) fn holding(&self) -> bool {
        self.dir.join("holding").exists()
    }

    /// Ends a held write.
    pub(crate) fn release(&self) {
        fs::write(self.dir.join("release"), "").expect("release the keychain");
    }
}

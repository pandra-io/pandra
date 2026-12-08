//! `[console]`: whether the console reads the mouse, as the file sets it.

use std::fs;

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{ContextOptions, console_mouse};
use pandra_test_support::{TempDir, hermetic_env};

#[test]
fn the_mouse_follows_the_file() {
    for (row, text, no_config, want) in [
        ("no file", None, false, true),
        (
            "no [console]",
            Some("[nested]\nmax-depth = 2\n"),
            false,
            true,
        ),
        (
            "mouse = false",
            Some("[console]\nmouse = false\n"),
            false,
            false,
        ),
        (
            "mouse = true",
            Some("[console]\nmouse = true\n"),
            false,
            true,
        ),
        (
            "an invalid file",
            Some("[console]\nmouse = false\n[defaults]\npermision = 1\n"),
            false,
            true,
        ),
        (
            "--no-config",
            Some("[console]\nmouse = false\n"),
            true,
            true,
        ),
    ] {
        let temp = TempDir::new();
        if let Some(text) = text {
            let file = temp.path().join("home/.config/pandra/config.toml");
            fs::create_dir_all(file.parent().expect("a directory")).expect("mkdir");
            fs::write(&file, text).expect("write");
        }
        let cx = ContextBuilder::new(temp.path())
            .vars(hermetic_env(temp.path()))
            .options(ContextOptions {
                no_config,
                ..ContextOptions::default()
            })
            .build()
            .expect("a context");
        assert_eq!(console_mouse(&cx), want, "{row}");
    }
}

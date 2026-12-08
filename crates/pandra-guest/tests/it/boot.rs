//! The boot file as process 1 reads it, and the keys it carries kept out of `Debug`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};
use std::{fs, os::unix::fs::symlink};

use pandra_guest::boot::{
    BootConfig, BootFileError, GuestFile, GuestNetwork, GuestSsh, GuestUser, MAX_BOOT_FILE_BYTES,
    ShareMount, read_boot_file,
};
use pandra_test_support::TempDir;
use serde_json::{Value, json};

fn config() -> BootConfig {
    BootConfig {
        hostname: "pandra-run".to_owned(),
        time: SystemTime::UNIX_EPOCH + Duration::new(1_795_000_000, 123),
        network: Some(GuestNetwork {
            address: [192, 168, 127, 2].into(),
            prefix_len: 24,
            gateway: [192, 168, 127, 1].into(),
        }),
        user: GuestUser {
            name: "agent".to_owned(),
            uid: 501,
            gid: 20,
            home: PathBuf::from("/home/agent"),
        },
        mounts: vec![
            ShareMount {
                name: "0".to_owned(),
                path: PathBuf::from("/Users/o'brien/work"),
                read_only: false,
            },
            ShareMount {
                name: "run".to_owned(),
                path: PathBuf::from("/Users/o'brien/run"),
                read_only: true,
            },
        ],
        files: vec![GuestFile {
            path: PathBuf::from("/etc/resolv.conf"),
            mode: 0o644,
            contents: "nameserver 192.168.127.1\n".to_owned(),
        }],
        ssh: GuestSsh {
            host_key: "HOST-PRIVATE-KEY".to_owned(),
            user_key: "ssh-ed25519 USER-PUBLIC-KEY pandra".to_owned(),
            stop_key: "ssh-ed25519 STOP-PUBLIC-KEY pandra".to_owned(),
        },
        ca_certificate: Some(
            "-----BEGIN CERTIFICATE-----\nRUN\n-----END CERTIFICATE-----\n".to_owned(),
        ),
    }
}

fn config_json() -> Value {
    serde_json::to_value(config()).expect("the configuration serializes")
}

fn write_json(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec(value).expect("JSON")).expect("write the boot file");
}

/// The configuration's JSON padded with spaces to exactly `len` bytes.
fn padded(path: &Path, len: u64) {
    let mut bytes = serde_json::to_vec(&config_json()).expect("JSON");
    bytes.resize(usize::try_from(len).expect("fits"), b' ');
    fs::write(path, bytes).expect("write the boot file");
}

/// What a read gave, as a label to compare; `Ok` carries the configuration.
fn outcome(result: Result<BootConfig, BootFileError>) -> Result<BootConfig, &'static str> {
    result.map_err(|error| match error {
        BootFileError::Missing => "missing",
        BootFileError::NotRegular => "not regular",
        BootFileError::TooLarge => "too large",
        BootFileError::Open(_) => "open",
        BootFileError::Read(_) => "read",
        BootFileError::Json(_) => "json",
    })
}

type Setup = fn(&Path);

#[test]
fn boot_file_rows() {
    let rows: [(&str, Setup, Result<BootConfig, &str>); 10] = [
        (
            "what serde wrote",
            |path| write_json(path, &config_json()),
            Ok(config()),
        ),
        (
            "exactly the bound",
            |path| padded(path, MAX_BOOT_FILE_BYTES),
            Ok(config()),
        ),
        (
            "one byte past the bound",
            |path| padded(path, MAX_BOOT_FILE_BYTES + 1),
            Err("too large"),
        ),
        (
            "an unknown field at the top",
            |path| {
                let mut value = config_json();
                value["extra"] = json!(1);
                write_json(path, &value);
            },
            Err("json"),
        ),
        (
            "an unknown field in a nested struct",
            |path| {
                let mut value = config_json();
                value["user"]["shell"] = json!("/bin/sh");
                write_json(path, &value);
            },
            Err("json"),
        ),
        (
            "a missing field",
            |path| {
                let mut value = config_json();
                value.as_object_mut().expect("an object").remove("hostname");
                write_json(path, &value);
            },
            Err("json"),
        ),
        (
            "text that is not JSON",
            |path| fs::write(path, "hostname = 1").expect("write"),
            Err("json"),
        ),
        (
            "a link to a valid file",
            |path| {
                let target = path.with_extension("target");
                write_json(&target, &config_json());
                symlink(&target, path).expect("link");
            },
            Err("not regular"),
        ),
        (
            "a FIFO nothing writes",
            |path| {
                let status = Command::new("/usr/bin/mkfifo")
                    .arg(path)
                    .status()
                    .expect("mkfifo");
                assert!(status.success(), "mkfifo {}", path.display());
            },
            Err("not regular"),
        ),
        ("nothing", |_| {}, Err("missing")),
    ];
    for (name, setup, expected) in rows {
        let dir = TempDir::new();
        let path = dir.path().join("boot.json");
        setup(&path);
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            // The receiver is gone only when the row already failed.
            let _ = sender.send(outcome(read_boot_file(&path)));
        });
        let got = receiver
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{name}: the read did not end within 10 s"));
        assert_eq!(got, expected, "{name}");
    }
}

#[test]
fn ssh_keys_stay_out_of_debug() {
    let config = config();
    for text in [format!("{:?}", config.ssh), format!("{config:?}")] {
        for key in ["HOST-PRIVATE-KEY", "USER-PUBLIC-KEY", "STOP-PUBLIC-KEY"] {
            assert!(!text.contains(key), "{key} in {text}");
        }
    }
}

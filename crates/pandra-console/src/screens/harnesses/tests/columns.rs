//! The Harnesses tab's columns in each mode, drawn from listings the tests build.

use crate::screens::harnesses::{Harnesses, Listing};
use crate::style::Coloring;
use crate::testing::lines;

/// This machine's platform in the samples of the spec's Harnesses tab.
const HERE: &str = "darwin-arm64";

/// A supported installation of `harness` as `harness list` lists it, of this machine when
/// `platform` is `None`.
fn installed(
    harness: pandra_protocol::HarnessKind,
    version: &str,
    source: pandra_protocol::InstallationSource,
    platform: Option<&str>,
    in_use: pandra_protocol::InUse,
) -> pandra_protocol::HarnessEntry {
    pandra_protocol::HarnessEntry {
        harness,
        version: Some(version.to_owned()),
        source,
        path: format!("/{harness}/{version}"),
        platform: platform.map(str::to_owned),
        support: pandra_protocol::SupportStatus {
            supported: true,
            reason: None,
            needs: None,
        },
        in_use,
        remediation: Vec::new(),
    }
}

/// A row of `harness` showing `installed`, or its `not installed` row, of a harness that is not
/// the default's.
fn harness_row(
    harness: pandra_protocol::HarnessKind,
    installed: Option<pandra_protocol::HarnessEntry>,
) -> crate::item::HarnessRow {
    crate::item::HarnessRow {
        kind: harness,
        installed,
        users: std::sync::Arc::from(Vec::new()),
        default: false,
        marked: false,
    }
}

/// The rows of the spec's samples: Claude Code of this machine, in use and the default's, and
/// the VM guest's build of it; Codex managed and pinned, and on `PATH`; Pi not installed.
fn spec_rows() -> Vec<crate::item::HarnessRow> {
    use pandra_protocol::{HarnessKind, InUse, InstallationSource};
    vec![
        crate::item::HarnessRow {
            default: true,
            marked: true,
            ..harness_row(
                HarnessKind::ClaudeCode,
                Some(installed(
                    HarnessKind::ClaudeCode,
                    "2.1.317",
                    InstallationSource::Managed,
                    None,
                    InUse::Yes,
                )),
            )
        },
        harness_row(
            HarnessKind::ClaudeCode,
            Some(installed(
                HarnessKind::ClaudeCode,
                "2.1.317",
                InstallationSource::Managed,
                Some("linux-arm64"),
                InUse::No,
            )),
        ),
        harness_row(
            HarnessKind::Codex,
            Some(installed(
                HarnessKind::Codex,
                "0.172.0",
                InstallationSource::Managed,
                None,
                InUse::Pinned,
            )),
        ),
        harness_row(
            HarnessKind::Codex,
            Some(installed(
                HarnessKind::Codex,
                "0.170.0",
                InstallationSource::SearchPath,
                None,
                InUse::No,
            )),
        ),
        harness_row(HarnessKind::Pi, None),
    ]
}

/// The Harnesses section once it read `rows` on a machine of the platform `here`, in `mode`.
fn loaded_with(
    rows: &[crate::item::HarnessRow],
    here: &str,
    mode: crate::layout::ScreenMode,
) -> Harnesses {
    let mut screen = Harnesses::new();
    let listing = Listing {
        items: Vec::new(),
        shown: rows.to_vec(),
        targets: Vec::new(),
        default: None,
        proposed: Vec::new(),
        warnings: Vec::new(),
        platform: here.to_owned(),
    };
    crate::screen::Screen::loaded(&mut screen, Ok(Box::new(listing)));
    crate::screen::Screen::set_mode(&mut screen, mode);
    screen
}

/// The rows of the Harnesses section showing `rows` on a machine of the platform `here` in `mode`,
/// drawn `width` columns wide, without their trailing spaces.
fn drawn_rows(
    rows: &[crate::item::HarnessRow],
    here: &str,
    mode: crate::layout::ScreenMode,
    width: u16,
) -> Vec<String> {
    let screen = loaded_with(rows, here, mode);
    let height = u16::try_from(rows.len()).expect("a height");
    lines(&crate::testing::render_screen(
        &screen,
        width,
        height,
        Coloring::Off,
    ))
    .iter()
    .map(|line| line.trim_end().to_owned())
    .collect()
}

#[test]
fn the_columns_give_each_value_its_place() {
    use crate::layout::ScreenMode;
    // Each mode, the panel's width inside its border, and the spec's sample.
    let samples = [
        (
            ScreenMode::Normal,
            24,
            vec![
                "claude-code *     in use",
                "claude-code linux-arm64",
                "codex managed     pinned",
                "codex PATH",
                "pi         not installed",
            ],
        ),
        (
            ScreenMode::Half,
            58,
            vec![
                "claude-code *           2.1.317 managed             in use",
                "claude-code linux-arm64 2.1.317 managed",
                "codex                   0.172.0 managed             pinned",
                "codex                   0.170.0 PATH",
                "pi                                           not installed",
            ],
        ),
        (
            ScreenMode::Full,
            78,
            vec![
                "claude-code * 2.1.317 darwin-arm64 managed                              in use",
                "claude-code   2.1.317 linux-arm64  managed",
                "codex         0.172.0 darwin-arm64 managed                              pinned",
                "codex         0.170.0 darwin-arm64 PATH",
                "pi                                                               not installed",
            ],
        ),
    ];
    for (mode, width, want) in samples {
        assert_eq!(
            drawn_rows(&spec_rows(), HERE, mode, width),
            want,
            "{mode:?}"
        );
    }
    // What follows the name is dim, and the name is not.
    let screen = loaded_with(&spec_rows(), HERE, ScreenMode::Normal);
    let buffer = crate::testing::render_screen(&screen, 24, 5, Coloring::On);
    let dim = |x: u16, y: u16| {
        buffer[(x, y)]
            .modifier
            .contains(ratatui::style::Modifier::DIM)
    };
    // Each cell: its column and row, and whether it is dim.
    let cells = [
        ("claude-code's c", 0, 1, false),
        ("linux-arm64's l", 12, 1, true),
        ("codex's c", 0, 2, false),
        ("managed's m", 6, 2, true),
    ];
    for (name, x, y, want) in cells {
        assert_eq!(dim(x, y), want, "{name}");
    }
}

/// A row of a managed installation of `harness`, of this machine when `platform` is `None`.
fn managed_row(
    harness: pandra_protocol::HarnessKind,
    version: &str,
    platform: Option<&str>,
    in_use: pandra_protocol::InUse,
) -> crate::item::HarnessRow {
    harness_row(
        harness,
        Some(installed(
            harness,
            version,
            pandra_protocol::InstallationSource::Managed,
            platform,
            in_use,
        )),
    )
}

/// Listings whose rows of one harness differ in what the normal mode marks, each with its name
/// and this machine's platform.
fn differing_listings() -> Vec<(&'static str, &'static str, Vec<crate::item::HarnessRow>)> {
    use pandra_protocol::{HarnessKind, InUse, InstallationSource};
    let codex = |version, source, in_use| {
        harness_row(
            HarnessKind::Codex,
            Some(installed(HarnessKind::Codex, version, source, None, in_use)),
        )
    };
    let guest = |version| {
        managed_row(
            HarnessKind::ClaudeCode,
            version,
            Some("linux-arm64"),
            InUse::No,
        )
    };
    let unsupported = |version| crate::item::HarnessRow {
        installed: guest(version)
            .installed
            .map(|entry| pandra_protocol::HarnessEntry {
                support: pandra_protocol::SupportStatus {
                    supported: false,
                    reason: Some(pandra_protocol::SupportReason::TooOld),
                    needs: None,
                },
                ..entry
            }),
        ..guest(version)
    };
    let managed_claude =
        |version, in_use| managed_row(HarnessKind::ClaudeCode, version, None, in_use);
    let codex_on = |platform| managed_row(HarnessKind::Codex, "0.172.0", platform, InUse::No);
    vec![
        ("spec", HERE, spec_rows()),
        (
            "two_managed",
            HERE,
            vec![
                codex("0.172.0", InstallationSource::Managed, InUse::Pinned),
                codex("0.170.0", InstallationSource::Managed, InUse::No),
                codex("0.171.0", InstallationSource::SearchPath, InUse::No),
            ],
        ),
        (
            "two_guest",
            HERE,
            vec![
                guest("2.1.3"),
                guest("2.1.2"),
                harness_row(HarnessKind::ClaudeCode, None),
            ],
        ),
        (
            "guest_beside_here",
            HERE,
            vec![
                harness_row(
                    HarnessKind::ClaudeCode,
                    Some(installed(
                        HarnessKind::ClaudeCode,
                        "2.1.300",
                        InstallationSource::Managed,
                        None,
                        InUse::No,
                    )),
                ),
                guest("2.1.300"),
                harness_row(HarnessKind::Pi, None),
            ],
        ),
        (
            "two_unsupported_guest",
            HERE,
            vec![
                unsupported("2.1.274"),
                unsupported("2.1.284"),
                harness_row(HarnessKind::ClaudeCode, None),
            ],
        ),
        (
            "pinned_default",
            HERE,
            vec![
                crate::item::HarnessRow {
                    default: true,
                    marked: true,
                    ..managed_claude("2.1.317", InUse::Pinned)
                },
                managed_claude("2.1.316", InUse::No),
            ],
        ),
        (
            "guest_of_this_platform",
            "linux-arm64",
            vec![codex_on(None), codex_on(Some("linux-arm64"))],
        ),
    ]
}

#[test]
fn the_rows_of_a_harness_differ() {
    use crate::layout::ScreenMode;
    let listings = differing_listings();

    // Each mode and its panel's width inside the border: the normal mode's on terminals of 80
    // and 90 columns, and the half mode's on terminals of 80 and 120 columns.
    let modes = [
        (ScreenMode::Normal, 24),
        (ScreenMode::Normal, 28),
        (ScreenMode::Half, 38),
        (ScreenMode::Half, 58),
        (ScreenMode::Full, 78),
    ];
    for (name, here, rows) in &listings {
        for (mode, width) in modes {
            let drawn = drawn_rows(rows, here, mode, width);
            for (at, row) in drawn.iter().enumerate() {
                for other in &drawn[at + 1..] {
                    assert_ne!(row, other, "{name} {mode:?} {width}: {drawn:#?}");
                }
            }
        }
    }
    // At 30 columns, as the normal mode's panel has on a terminal of 100.
    assert_eq!(
        drawn_rows(&listings[1].2, HERE, ScreenMode::Normal, 30),
        [
            "codex managed 0.172.0   pinned",
            "codex managed 0.170.0",
            "codex PATH"
        ]
    );
    // Too long for the row: what follows the name loses its start, and the version stays.
    assert_eq!(
        drawn_rows(&listings[2].2, HERE, ScreenMode::Normal, 24)[..2],
        ["claude-code …rm64 2.1.3", "claude-code …rm64 2.1.2"]
    );
    // The default's mark stays beside the name, and the version keeps its last columns.
    assert_eq!(
        drawn_rows(&listings[5].2, HERE, ScreenMode::Normal, 24),
        ["claude-co * ….317 pinned", "claude-code 2.1.316"]
    );
    // In the half mode on a terminal of 80 columns, the guest's row keeps its platform's end.
    assert_eq!(
        drawn_rows(&listings[3].2, HERE, ScreenMode::Half, 38),
        [
            "claude-… 2.1.300 managed",
            "cla…rm64 2.1.300 managed",
            "pi                       not installed"
        ]
    );
    // Too long for the name as well: the name is cut too, and the version's end stays.
    assert_eq!(
        drawn_rows(&listings[4].2, HERE, ScreenMode::Normal, 24)[..2],
        ["claud….274 not supported", "claud….284 not supported"]
    );
}

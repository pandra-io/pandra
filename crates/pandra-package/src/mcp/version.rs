//! The version grammars that pin a package method (specification section 4.1): an exact
//! semantic version for `npm` and `oci`, within npm's limits for `npm`, and a PEP 440 version in
//! its canonical spelling for `pypi`.

/// The most characters in a version that npm reads as a version (node-semver's `MAX_LENGTH`);
/// npm reads a longer one as a dist-tag.
const MAX_NPM_VERSION_CHARS: usize = 256;

/// The largest major, minor, or patch number that npm reads as a version (JavaScript's
/// `Number.MAX_SAFE_INTEGER`, 2^53 - 1); npm reads a version with a larger one as a dist-tag.
const MAX_NPM_VERSION_NUMBER: u64 = 9_007_199_254_740_991;

/// The pre-release labels of PEP 440's canonical pattern, none of which begins another.
const PEP440_PRE_RELEASES: [&str; 3] = ["a", "b", "rc"];

/// The labels that follow the pre-release in PEP 440's canonical pattern, in their order.
const PEP440_POST_AND_DEV: [&str; 2] = [".post", ".dev"];

/// Reports whether `version` is one exact Semantic Versioning 2.0.0 version:
/// `MAJOR.MINOR.PATCH`, each a number without a leading zero, then optionally `-` and pre-release
/// identifiers, and optionally `+` and build identifiers. Numbers have no size limit.
///
/// Identifiers are dot-separated, non-empty, and made of ASCII letters, digits, and `-`; a
/// numeric pre-release identifier has no leading zero.
pub fn is_semver(version: &str) -> bool {
    let (rest, build) = match version.split_once('+') {
        Some((rest, build)) => (rest, Some(build)),
        None => (version, None),
    };
    let (core, pre_release) = match rest.split_once('-') {
        Some((core, pre_release)) => (core, Some(pre_release)),
        None => (rest, None),
    };
    let mut numbers = core.split('.');
    let core_ok = (0..3).all(|_| numbers.next().is_some_and(is_number)) && numbers.next().is_none();
    core_ok
        && pre_release.is_none_or(|text| are_identifiers(text, has_no_leading_zero))
        && build.is_none_or(|text| are_identifiers(text, |_| true))
}

/// Reports whether `version` is an exact semantic version that npm reads as one: at most 256
/// characters, with a major, minor, and patch of at most 2^53 - 1. npm reads any other spec after
/// `<name>@` that is not a range as a dist-tag, which its publisher can move to another release.
pub fn is_npm_version(version: &str) -> bool {
    // An exact semantic version is ASCII, so bytes count characters, and its core is the three
    // numbers before the first `-` or `+`.
    is_semver(version)
        && version.len() <= MAX_NPM_VERSION_CHARS
        && version
            .split(['-', '+'])
            .next()
            .unwrap_or(version)
            .split('.')
            .all(|number| {
                number
                    .parse::<u64>()
                    .is_ok_and(|number| number <= MAX_NPM_VERSION_NUMBER)
            })
}

/// Reports whether `number` is decimal digits without a leading zero, of any length.
fn is_number(number: &str) -> bool {
    !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) && has_no_leading_zero(number)
}

/// Reports whether `text` is dot-separated identifiers of a semantic version, each non-empty, of
/// ASCII letters, digits, and `-`, and accepted by `numeric_ok` when it has digits only.
fn are_identifiers(text: &str, numeric_ok: fn(&str) -> bool) -> bool {
    text.split('.').all(|identifier| {
        !identifier.is_empty()
            && identifier
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && (!identifier.bytes().all(|b| b.is_ascii_digit()) || numeric_ok(identifier))
    })
}

/// Reports whether `digits` is `0` or does not start with `0`.
fn has_no_leading_zero(digits: &str) -> bool {
    digits == "0" || !digits.starts_with('0')
}

/// Reports whether `version` matches PEP 440's canonical version pattern (appendix B):
/// `^([1-9][0-9]*!)?(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))*((a|b|rc)(0|[1-9][0-9]*))?(\.post(0|[1-9][0-9]*))?(\.dev(0|[1-9][0-9]*))?$`.
///
/// No part of a version has another spelling in it, so no other separator, pre-release name,
/// letter case, leading zero, local version, whitespace, or `v` prefix is accepted; release
/// segments are not padded, so `1` and `1.0` both match. Numbers have no size limit.
pub fn is_pep440(version: &str) -> bool {
    let mut rest = version;
    if let Some((epoch, release)) = version.split_once('!') {
        if epoch == "0" || !is_number(epoch) {
            return false;
        }
        rest = release;
    }
    if !take_number(&mut rest) {
        return false;
    }
    // A `.` followed by a letter begins `.post` or `.dev`, not another release number.
    while let Some(after) = rest
        .strip_prefix('.')
        .filter(|after| after.starts_with(|c: char| c.is_ascii_digit()))
    {
        rest = after;
        if !take_number(&mut rest) {
            return false;
        }
    }
    let pre_release = PEP440_PRE_RELEASES
        .iter()
        .find(|label| rest.starts_with(**label));
    for label in pre_release.into_iter().chain(&PEP440_POST_AND_DEV) {
        if let Some(after) = rest.strip_prefix(label) {
            rest = after;
            if !take_number(&mut rest) {
                return false;
            }
        }
    }
    rest.is_empty()
}

/// Removes a number without a leading zero from the start of `text` and reports whether it was
/// there; the digits of a number with a leading zero stay, so the version does not match.
fn take_number(text: &mut &str) -> bool {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let found = is_number(&text[..digits]);
    if found {
        *text = &text[digits..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_versions() {
        for (version, valid) in [
            ("1.2.3", true),
            ("0.0.0", true),
            // Three numbers without leading zeros, of any size.
            ("1.2", false),
            ("1.2.3.4", false),
            ("1..3", false),
            ("1.02.3", false),
            ("a.2.3", false),
            ("18446744073709551616.0.0", true),
            // Pre-release identifiers: letters, digits, and `-`, with no leading zero when
            // numeric, and no bound on their size.
            ("1.2.3-alpha.1", true),
            ("1.2.3-0", true),
            ("1.2.3-x-y", true),
            ("1.2.3-01a", true),
            ("1.2.3-99999999999999999999", true),
            ("1.2.3-01", false),
            ("1.2.3-", false),
            ("1.2.3-a..b", false),
            ("1.2.3-a_b", false),
            // Build identifiers, where leading zeros are allowed.
            ("1.2.3+001", true),
            ("1.2.3-rc.1+build.5", true),
            ("1.2.3+", false),
            ("1.2.3+a+b", false),
            // Nothing around the version.
            ("v1.2.3", false),
            (" 1.2.3", false),
        ] {
            assert_eq!(is_semver(version), valid, "{version:?}");
        }
    }

    #[test]
    fn npm_versions_stay_within_what_npm_reads_as_a_version() {
        // 256 and 257 characters.
        let longest = format!("1.0.0-{}", "a".repeat(250));
        let too_long = format!("1.0.0-{}", "a".repeat(251));
        for (version, valid) in [
            ("9007199254740991.0.0", true),
            ("9007199254740992.0.0", false),
            (&longest, true),
            (&too_long, false),
        ] {
            assert_eq!(is_npm_version(version), valid, "{version:?}");
        }
    }

    #[test]
    fn pep440_versions_in_their_canonical_spelling() {
        for (version, valid) in [
            // Every part, with a number above 64 bits.
            ("1!2.18446744073709551616rc3.post4.dev5", true),
            // Another separator, another pre-release name, a leading zero, and a local version.
            ("1.0-rc1", false),
            ("1.0alpha1", false),
            ("01.2", false),
            ("1.0+abc.5", false),
        ] {
            assert_eq!(is_pep440(version), valid, "{version:?}");
        }
    }
}

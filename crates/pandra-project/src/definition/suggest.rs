//! The valid name to suggest for a misspelled one.

/// The largest edit distance at which a valid name is suggested; further names are more likely
/// another word than a typo.
const MAX_DISTANCE: usize = 2;

/// Returns the name of `known` closest to `key` within two edits, the first of the closest when
/// several tie.
pub fn closest<'k>(key: &str, known: &[&'k str]) -> Option<&'k str> {
    let key: Vec<char> = key.chars().collect();
    known
        .iter()
        .filter_map(|candidate| {
            let candidate_chars: Vec<char> = candidate.chars().collect();
            // The distance is at least the difference in length, which also bounds the work an
            // arbitrarily long key costs.
            if key.len().abs_diff(candidate_chars.len()) > MAX_DISTANCE {
                return None;
            }
            let distance = strsim::generic_levenshtein(&key, &candidate_chars);
            (distance <= MAX_DISTANCE).then_some((distance, *candidate))
        })
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_the_closest_key_within_two_edits() {
        let known = ["env", "rev", "skills", "license"];
        for (key, want) in [
            // One edit from both `env` and `rev`: the earlier key wins.
            ("rnv", Some("env")),
            ("skils", Some("skills")),
            // A substitution and a deletion.
            ("licences", Some("license")),
            ("description", None),
            ("", None),
        ] {
            assert_eq!(closest(key, &known), want, "{key:?}");
        }
    }
}

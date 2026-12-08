//! Whole-value header substitution: a placeholder is replaced only when it is the entire value,
//! in one of its binding's forms, of the header it was bound to.

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use pandra_protocol::HeaderForm;
use pandra_secrets::SecretValue;

use crate::{Origin, Placeholder, ProxyPlan};

/// One binding as the forwarder applies it.
#[derive(Debug)]
pub(crate) struct HeaderRule {
    pub(crate) name: HeaderName,
    pub(crate) form: HeaderForm,
    pub(crate) placeholder: Placeholder,
    pub(crate) value: SecretValue,
}

impl HeaderRule {
    /// The plan's bindings grouped by origin; the values move, nothing is copied.
    pub(crate) fn from_plan(plan: ProxyPlan) -> HashMap<Origin, Vec<HeaderRule>> {
        let mut rules: HashMap<Origin, Vec<HeaderRule>> = HashMap::new();
        for planned in plan.bindings {
            let binding = planned.binding;
            rules.entry(binding.origin).or_default().push(HeaderRule {
                name: planned.name,
                form: binding.form,
                placeholder: planned.placeholder,
                value: binding.value,
            });
        }
        rules
    }
}

/// Replaces every header of `headers` whose name is a rule's and whose whole value is that rule's
/// expected form, and returns the placeholders it replaced, each once, in the rules' order.
pub(crate) fn substitute(headers: &mut HeaderMap, rules: &[HeaderRule]) -> Vec<Placeholder> {
    let mut replaced: Vec<Placeholder> = Vec::new();
    for rule in rules {
        // Every occurrence of the header is checked on its own: one that matches gets the value,
        // the others stay exactly as sent. `get_all` keeps insertion order, and so does `append`.
        let values: Vec<HeaderValue> = headers.get_all(&rule.name).iter().cloned().collect();
        let replacements: Vec<Option<HeaderValue>> = values
            .iter()
            .map(|value| replacement(rule, value))
            .collect();
        if replacements.iter().all(Option::is_none) {
            continue;
        }
        headers.remove(&rule.name);
        for (value, replacement) in values.into_iter().zip(replacements) {
            headers.append(rule.name.clone(), replacement.unwrap_or(value));
        }
        if !replaced.contains(&rule.placeholder) {
            replaced.push(rule.placeholder.clone());
        }
    }
    replaced
}

/// The value that takes the place of `value` for `rule`, or `None` when `value` is not exactly
/// one of the rule's forms of its placeholder. Never a substring.
fn replacement(rule: &HeaderRule, value: &HeaderValue) -> Option<HeaderValue> {
    let sent = value.as_bytes();
    let placeholder = rule.placeholder.as_str().as_bytes();
    let real = rule.value.expose();
    let text = match rule.form {
        HeaderForm::Whole => (sent == placeholder).then(|| real.to_owned())?,
        HeaderForm::Bearer => {
            scheme_before(sent, &[b"Bearer"], placeholder).map(|_| format!("Bearer {real}"))?
        }
        HeaderForm::Authorization => {
            match scheme_before(sent, &[b"Bearer", b"token"], placeholder) {
                Some(scheme) => format!("{scheme} {real}"),
                None => basic(sent, placeholder, real)?,
            }
        }
    };
    // Checked when the value was planned or replaced (`value_fits`), so this cannot fail.
    let mut value = HeaderValue::from_str(&text).expect("the plan validated the header value");
    // Kept out of HPACK tables and printed as `Sensitive` by a header map's `Debug`.
    value.set_sensitive(true);
    Some(value)
}

/// `sent`'s scheme, as sent, when `sent` is one of `schemes` in any letter case, one space, and
/// `placeholder`.
fn scheme_before<'a>(sent: &'a [u8], schemes: &[&[u8]], placeholder: &[u8]) -> Option<&'a str> {
    let (scheme, rest) = split_at_space(sent)?;
    let known = schemes
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known));
    if !known || rest != placeholder {
        return None;
    }
    // One of the ASCII schemes, so it is text.
    std::str::from_utf8(scheme).ok()
}

/// The `Basic` credential with `real` as its password, when `sent` is `Basic` in any letter case,
/// one space, and the standard base64 of a user, a colon, and `placeholder`: the user is
/// everything before the first colon and may be empty.
fn basic(sent: &[u8], placeholder: &[u8], real: &str) -> Option<String> {
    let mut credential = basic_credential(sent)?;
    let colon = credential.iter().position(|&byte| byte == b':')?;
    if credential[colon + 1..] != *placeholder {
        return None;
    }
    credential.truncate(colon + 1);
    credential.extend_from_slice(real.as_bytes());
    Some(format!("Basic {}", STANDARD.encode(credential)))
}

/// The decoded credential of `sent` when it is `Basic` in any letter case, one space, and standard
/// base64 with padding.
pub(crate) fn basic_credential(sent: &[u8]) -> Option<Vec<u8>> {
    let (scheme, encoded) = split_at_space(sent)?;
    if !scheme.eq_ignore_ascii_case(b"Basic") {
        return None;
    }
    STANDARD.decode(encoded).ok()
}

/// `value` before and after its first space.
fn split_at_space(value: &[u8]) -> Option<(&[u8], &[u8])> {
    let space = value.iter().position(|&byte| byte == b' ')?;
    Some((&value[..space], &value[space + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &'static str, form: HeaderForm, placeholder: &str, value: &str) -> HeaderRule {
        HeaderRule {
            name: HeaderName::from_static(name),
            form,
            placeholder: Placeholder(placeholder.to_owned()),
            value: SecretValue::new(value.to_owned()),
        }
    }

    #[test]
    fn substitution_rows() {
        let rules = [
            rule("authorization", HeaderForm::Bearer, "pandra-ph-aaaa", "tok"),
            rule("x-api-key", HeaderForm::Whole, "pandra-ph-bbbb", "key"),
        ];
        for (name, sent, expect) in [
            ("authorization", "Bearer pandra-ph-aaaa", "Bearer tok"),
            // The scheme's case.
            ("authorization", "bearer pandra-ph-aaaa", "Bearer tok"),
            // Two spaces: not the form.
            (
                "authorization",
                "Bearer  pandra-ph-aaaa",
                "Bearer  pandra-ph-aaaa",
            ),
            // Bare, but the form is Bearer.
            ("authorization", "pandra-ph-aaaa", "pandra-ph-aaaa"),
            (
                "authorization",
                "Bearer pandra-ph-aaaa-and-more",
                "Bearer pandra-ph-aaaa-and-more",
            ),
            (
                "authorization",
                "Token pandra-ph-aaaa",
                "Token pandra-ph-aaaa",
            ),
            ("x-api-key", "pandra-ph-bbbb", "key"),
            (
                "x-api-key",
                "Bearer pandra-ph-bbbb",
                "Bearer pandra-ph-bbbb",
            ),
            // Another rule's placeholder.
            ("x-api-key", "pandra-ph-aaaa", "pandra-ph-aaaa"),
            // Another header.
            ("x-other", "pandra-ph-bbbb", "pandra-ph-bbbb"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).expect("name"),
                HeaderValue::from_static(sent),
            );
            substitute(&mut headers, &rules);
            assert_eq!(headers.get(name).expect("kept"), expect, "{name}: {sent}");
        }
    }

    #[test]
    fn repeated_headers_are_handled_each() {
        let rules = [rule(
            "x-api-key",
            HeaderForm::Whole,
            "pandra-ph-bbbb",
            "key",
        )];
        let mut headers = HeaderMap::new();
        headers.append("x-api-key", HeaderValue::from_static("pandra-ph-bbbb"));
        headers.append("x-api-key", HeaderValue::from_static("other"));
        substitute(&mut headers, &rules);
        let values: Vec<_> = headers.get_all("x-api-key").iter().collect();
        assert_eq!(values, ["key", "other"]);
    }
}

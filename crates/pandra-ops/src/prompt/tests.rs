use super::*;

use pandra_protocol::SecretName;

fn name(text: &str) -> SecretName {
    SecretName::try_new(text).expect("a secret name")
}

#[test]
fn text_checks_refuse_with_their_reason() {
    let mut names = SecretNames::new([name("a")]);
    names.hold(name("b"), 1);
    names.hold(name("c"), 0);
    let secret_name = TextCheck::SecretName { names, own: 0 };
    let target_name = TextCheck::TargetName {
        taken: Arc::new(BTreeSet::from(["work".to_owned()])),
    };
    let empty_or_number = TextCheck::EmptyOr(Box::new(TextCheck::Number));
    let rows: [(&str, &TextCheck, &str, Result<(), &str>); 22] = [
        ("empty", &TextCheck::NotEmpty, "", Err("a value is needed")),
        ("not empty", &TextCheck::NotEmpty, "a", Ok(())),
        (
            "blank",
            &TextCheck::NotBlank,
            "  ",
            Err("a value is needed"),
        ),
        ("not blank", &TextCheck::NotBlank, " a ", Ok(())),
        (
            "no braces",
            &TextCheck::HeaderTemplate,
            "Bearer",
            Err("a template with exactly one {} and no other braces"),
        ),
        (
            "a template",
            &TextCheck::HeaderTemplate,
            "Bearer {}",
            Ok(()),
        ),
        (
            "not an ARN",
            &TextCheck::AwsSecretArn,
            "my-secret",
            Err("\"my-secret\" is not an AWS Secrets Manager ARN (arn:aws:secretsmanager:...)"),
        ),
        (
            "an ARN",
            &TextCheck::AwsSecretArn,
            "arn:aws:secretsmanager:us-east-1:1:secret:x",
            Ok(()),
        ),
        (
            "not a variable",
            &TextCheck::VariableName,
            "my-var",
            Err(
                "\"my-var\" is not a variable name: use letters, digits, and _, not starting with a digit",
            ),
        ),
        ("a variable", &TextCheck::VariableName, "MY_VAR", Ok(())),
        (
            "not a secret name",
            &secret_name,
            "Bad Name",
            Err(
                "a secret name is 1 to 64 characters of a-z, 0-9, and -, starting with a letter or digit",
            ),
        ),
        (
            "the file's",
            &secret_name,
            "a",
            Err("the file already defines secret a"),
        ),
        (
            "another input's",
            &secret_name,
            "b",
            Err("another input of this command uses secret b"),
        ),
        ("its own", &secret_name, "c", Ok(())),
        ("a free name", &secret_name, "d", Ok(())),
        (
            "not a target name",
            &target_name,
            "Work",
            Err(
                "\"Work\" is not a target name: use 1 to 64 characters a-z, 0-9, and -, starting with a letter or digit",
            ),
        ),
        (
            "a target of the file",
            &target_name,
            "work",
            Err("the file already defines target work"),
        ),
        ("a free target name", &target_name, "work-2", Ok(())),
        ("empty-or, empty", &empty_or_number, "", Ok(())),
        ("empty-or, text", &empty_or_number, "abc", Err("a number")),
        ("anything", &TextCheck::Any, "", Ok(())),
        ("anything at all", &TextCheck::Any, "\u{1b}", Ok(())),
    ];
    for (row, check, text, expected) in rows {
        assert_eq!(check.check(text), expected.map_err(str::to_owned), "{row}");
    }
}

#[test]
fn a_release_version_must_be_exact() {
    let rows: [(&str, &str, Result<(), &str>); 3] = [
        (
            "two numbers",
            "2.1",
            Err("\"2.1\" is not a harness version"),
        ),
        (
            "a suffix",
            "2.1.317-beta",
            Err("\"2.1.317-beta\" is not a harness version"),
        ),
        ("exact", "2.1.317", Ok(())),
    ];
    for (row, text, expected) in rows {
        assert_eq!(
            TextCheck::ReleaseVersion.check(text),
            expected.map_err(str::to_owned),
            "{row}"
        );
    }
}

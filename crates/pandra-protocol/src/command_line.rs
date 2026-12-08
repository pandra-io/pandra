//! Command lines that fix a failure, kept as arguments and quoted only when shown.

/// A command line as its arguments, the program first, so that it is quoted for a shell only when
/// it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLine(Vec<String>);

impl CommandLine {
    /// Creates a command line from its arguments, the program first.
    pub fn new<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self(args.into_iter().map(Into::into).collect())
    }

    /// Returns the arguments, the program first.
    pub fn args(&self) -> &[String] {
        &self.0
    }

    /// Returns the command line as sh, bash, and zsh read it back into the same arguments.
    ///
    /// The arguments are separated by one space. An argument that is empty, starts with `=`, or
    /// has a character outside `[A-Za-z0-9@%+=:,./_-]`, the characters Python's `shlex.quote` also
    /// leaves bare, is written in single quotes, with each `'` in it written as `'\''`. A leading
    /// `=` is quoted because zsh replaces `=name` with the path of the command `name`. Other
    /// characters, control characters among them, are kept as they are, so text shown to people
    /// still has to be escaped.
    pub fn render(&self) -> String {
        let mut line = String::new();
        for (index, arg) in self.0.iter().enumerate() {
            if index > 0 {
                line.push(' ');
            }
            if !arg.is_empty() && !arg.starts_with('=') && arg.bytes().all(is_bare) {
                line.push_str(arg);
            } else {
                line.push('\'');
                line.push_str(&arg.replace('\'', r"'\''"));
                line.push('\'');
            }
        }
        line
    }
}

/// The punctuation that means nothing to sh, bash, or zsh in an argument after the program, except
/// for a leading `=` in zsh, so that an argument of it, letters, and digits needs no quotes.
const BARE_PUNCTUATION: &[u8] = b"@%+=:,./_-";

/// Reports whether `byte` can be written outside quotes.
fn is_bare(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || BARE_PUNCTUATION.contains(&byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_quotes_only_what_a_shell_would_read_differently() {
        assert_eq!(
            CommandLine::new(["pandra", "init", "--name", "NAME"]).render(),
            "pandra init --name NAME"
        );
        assert_eq!(
            CommandLine::new(["pandra", "run", "./my agent", "--prompt", "it's"]).render(),
            r"pandra run './my agent' --prompt 'it'\''s'"
        );
        assert_eq!(CommandLine::new(["x", ""]).render(), "x ''");
        // Every bare character stays bare, except a leading `=`, which zsh would expand.
        assert_eq!(
            CommandLine::new(["x", "a@b%c+d=e:f,g.h/i_j-k", "=foo"]).render(),
            "x a@b%c+d=e:f,g.h/i_j-k '=foo'"
        );
        // Shell syntax is always quoted.
        assert_eq!(
            CommandLine::new(["x", "$a", "*", "?", "~", ";", "`", "!", "&", "|", "#", r"\"])
                .render(),
            r"x '$a' '*' '?' '~' ';' '`' '!' '&' '|' '#' '\'"
        );
    }

    /// Arguments that hold what a terminal would act on or hide, each beside text that a shell
    /// quotes otherwise: a tab, a zero-width space, an escape after a quote, a newline after a
    /// backslash, and text a shell reads as syntax.
    const ESCAPED: [&str; 6] = [
        "a\tb",
        "\u{200b}c",
        "it's\u{1b}",
        "d\\\n",
        "\"q\" $x",
        "日本",
    ];

    #[test]
    fn a_shown_command_writes_what_a_terminal_would_escape_as_bytes() {
        let line = CommandLine::new(["x"].into_iter().chain(ESCAPED));

        let shown = pandra_package::ShownCommand(line.render()).to_string();

        assert_eq!(
            shown,
            r#"x 'a'$'\x09''b' $'\xe2\x80\x8b''c' 'it'\''s'$'\x1b' 'd\'$'\x0a' '"q" $x' '日本'"#
        );
    }

    /// The arguments `script` prints, one per NUL, as `shell` reads them with an empty
    /// environment, so no startup file the caller's environment names runs.
    fn read_back(shell: &str, script: &str) -> Vec<Vec<u8>> {
        let out = std::process::Command::new(shell)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args(["-c", script])
            .output()
            .expect("run the shell");
        assert!(out.status.success(), "{shell}: {script}");
        let mut args: Vec<Vec<u8>> = out.stdout.split(|&b| b == 0).map(<[u8]>::to_vec).collect();
        assert_eq!(args.pop(), Some(Vec::new()), "{shell}: {script}");
        args
    }

    #[test]
    fn a_rendered_command_reads_back_as_its_arguments_in_sh() {
        let line = CommandLine::new(["printf", "%s\\0"].into_iter().chain(ESCAPED));

        let read = read_back("sh", &line.render());

        let expected: Vec<&[u8]> = ESCAPED.iter().map(|arg| arg.as_bytes()).collect();
        assert_eq!(read, expected);
    }

    #[test]
    fn a_shown_command_reads_back_as_its_arguments_in_bash() {
        let line = CommandLine::new(["printf", "%s\\0"].into_iter().chain(ESCAPED));

        let read = read_back(
            "bash",
            &pandra_package::ShownCommand(line.render()).to_string(),
        );

        let expected: Vec<&[u8]> = ESCAPED.iter().map(|arg| arg.as_bytes()).collect();
        assert_eq!(read, expected);
    }
}

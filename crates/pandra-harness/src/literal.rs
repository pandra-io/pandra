//! Prompts a harness would read as one of its own commands rather than as text for the model.

/// The command `prompt` would run on a harness whose commands are `commands`: its
/// [`leading_command`], when it is one of them. A path such as `/tmp/a` is not a command.
pub fn listed_command<'a>(prompt: &'a str, commands: &[String]) -> Option<&'a str> {
    let word = leading_command(prompt)?;
    commands
        .iter()
        .any(|command| command == word)
        .then_some(word)
}

/// The word right after a leading `/` of `prompt`, cut at whitespace or U+FEFF (which
/// JavaScript's `\s` counts); `None` when `prompt` does not start with `/`.
pub fn leading_command(prompt: &str) -> Option<&str> {
    prompt
        .strip_prefix('/')?
        .split(|c: char| c.is_whitespace() || c == '\u{feff}')
        .next()
}

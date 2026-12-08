//! How a person signs in to a harness, which `pandra harness login` starts and a run's steps name.

/// How a person signs in to a harness: the harness's own sign-in command, which `pandra harness
/// login` starts, and what the step that signs in says to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignIn {
    /// The arguments after the harness's program that start its sign-in, such as `auth login`.
    pub args: &'static [&'static str],
    /// Whether the sign-in names the provider to sign in to, after `args`.
    pub provider: SignInProvider,
    /// The ways the sign-in offers, its default first, each with the arguments it adds.
    pub methods: &'static [SignInMethod],
    /// What the step that signs in says to do.
    pub description: &'static str,
    /// The variables the sign-in sets over the user's, as a run sets them, such as the switch
    /// that keeps the harness from updating itself.
    pub env: &'static [(&'static str, &'static str)],
}

/// Whether a harness's sign-in names the provider it signs in to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInProvider {
    /// The sign-in takes no provider.
    None,
    /// The sign-in needs the provider, as its argument after [`SignIn::args`].
    Required,
}

/// A way a harness's sign-in offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignInMethod {
    /// The way as the question names it; for a sign-in that takes a provider, shown after the
    /// provider's name.
    pub label: &'static str,
    /// The arguments the way adds to the sign-in's command.
    pub args: &'static [&'static str],
}

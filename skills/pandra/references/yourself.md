# Which agent you are

Inside a run that Pandra started, your environment says which run and agent you are: `PANDRA_RUN_ID` is your run, `PANDRA_PARENT_RUN_ID` the run of the agent that started you (unset when the user started you), `PANDRA_AGENT` your agent, such as `github.com/acme/agents/reviewer`, and `PANDRA_AGENT_DIGEST` the exact package you run.

Look further only when you mean to change your own instructions or skills, to report a problem in them, or when the user asks about you:

```sh
"${PANDRA_BIN:-pandra}" session inspect --json
```

Without a session it shows the one you are in. When your package was built from a Git repository, `sessions[0].provenance.source` gives the repository (`uri`), the commit (`revision`), and the directory (`path`) in it; when `PANDRA_AGENT` is a directory, that directory is your project. Start from the project's `pandra.toml`: your instructions are its inline text or the files it names, and your skills are its own, its plugins', or those of the agent it builds on, which `sessions[0].provenance.base` names when that agent comes from elsewhere. This skill is Pandra's, added to every run, and not part of your package. Propose a change to the user; do not edit your own definition unless they ask you to.

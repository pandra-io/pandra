# Share an agent on GitHub

Push the `python-developer` project of [Build Agents](../quickstart.md#build-agents) to a GitHub repository, tag a release, and run that release from another machine. Anyone who can read the repository runs it the same way. `you` stands for your GitHub account. The sample comes from a test Git server, with its address replaced by `github.com/you/python-developer`, and your digests differ. The samples come from a smaller agent with one skill and the description `Writes code test first`; yours shows your agent's description, skills, and MCP servers.

## 1. Push the project

If you pushed the project in [Share Agents](../quickstart.md#share-agents), go to step 2. Otherwise, commit `pandra.toml`, `pandra.lock`, and `instructions.md`, and push them to a new repository, here with the [GitHub CLI](https://cli.github.com):

```sh
cd python-developer
git init
git add pandra.toml pandra.lock instructions.md
git commit -m "Add python-developer"
gh repo create python-developer --private --source . --push
```

`pandra.lock` pins the commit of each skill, so every machine that runs the agent gets the same skills. A private repository works with the Git credentials you already have: Pandra fetches with your `git` command, as `git clone` does.

## 2. Tag a release

Tag the commit with the `version` in `pandra.toml`, so others can run this release by its tag:

```sh
git tag v0.1.0
git push origin v0.1.0
```

For the next release, change `version` to `0.2.0`, commit, and tag `v0.2.0`.

## 3. Run it from another machine

Name the repository and the tag. The first run asks you to approve the agent, even your own, and shows what it contains (shortened here):

```sh
pandra run github.com/you/python-developer@v0.1.0 --headless \
    --prompt "Write a failing test for an add function."
```

```text
  Source:                github.com/you/python-developer
  Digest:                sha256:20ef69d97ced5733a1495624044b4ee69a7222745ad8df4b5573519bc2577b9a
  Description:           Writes code test first
  Skills:                test-driven-development
  Runs on:               the host as you; --backend vm runs it in a VM
Approving also covers later revisions of this source that add no MCP server,
change none, pre-approve no new tool, add or change no hook, and change no
file its hooks run.
✓ Approve this agent? Yes
Approved python-developer 0.1.0
...
```

So `pandra run github.com/you/python-developer@v0.2.0` starts without asking, as long as that release adds no MCP server, changes none, pre-approves no new tool, adds or changes no hook, and changes no file its hooks run.

A repository can also hold several agents, each in its own directory. Others then name the directory after the repository, such as `github.com/you/agents/python-developer@v0.1.0` for the agent in `python-developer/` of the repository `you/agents`.

[Learn more about sharing through Git →](../share/publishing.md#sharing-through-git)

---
name: pandra-release
description: Use when releasing Pandra - the release and publish workflows, the pandra.io redirect rules, the site's deployment and access, the checks of a published release, patch releases, and updating the VM kernel and base image.
---

# Releasing Pandra

A release starts when the signed tag `vX.Y.Z` is pushed: `release.yml` builds the four archives, `sha256.sum`, `install.sh`, and every schema that `pandra schema --json` of the built binary lists with the kind `file`, attests the archives and `install.sh`, and creates a draft release. In a release, it first pushes the Linux arm64 binary as the image `ghcr.io/<owner>/pandra-guest:X.Y.Z`, which a VM run boots, and the other builds pin that image by digest. The owner publishes the draft, and publishing starts `publish.yml`, which builds and pushes the container image from the attested Linux archives. The jobs that push, attest, or create a release wait for the owner's approval in the `release` environment. Only an admin can push a `v*` tag, and nobody can move or delete one.

A dispatch of `release.yml` on any ref is a dry run: it builds and checks the assets as the artifact `release-assets`, and pushes, attests, and creates nothing.

## The site

Cloudflare Workers Builds deploys `main` to the site at `https://pandra.io` and uploads a preview of every other branch that changes the docs, each at its own Version URL on `workers.dev`. Until the first release, Cloudflare Access lets only the maintainers open either.

## The VM kernel and base image

A Pandra build pins the guest kernel and the base image by digest, in `vm/kernel/PIN` and `vm/base/PIN`, and the next release ships the pins. A kernel or image fix that matters is a reason for a release. To update either one:

1. Change the kernel's `vm/kernel/VERSION` as `vm/kernel/README.md` says under "Update it", or the base image's `FROM` digest or an `ARG` of `vm/base/Dockerfile` as `vm/base/README.md` says under "Update a pin". A third-party binary the base image adds keeps its license file in the image, as the README lists them.
2. Build, check, and push it from that commit by the "Publish it" steps of the same README. For the base image, `check-image` passes on the pushed digest before you write its `PIN` line. These pushes are not attested, since an attestation needs GitHub Actions.
3. Commit the new `PIN` lines, check their form with `cargo xtask test -p pandra-vm --lib`, and open one pull request with both commits.
4. Before a package is made public, delete in the package's settings on GitHub each version that nothing references, since a public package serves every version by its digest: a `vm-base` or `vm-kernel` version that no `PIN` names, such as an image whose check failed. Keep every `vm-kernel-source` version that a kept kernel's label `io.pandra.vm-kernel.source` names, since that source is what the kernel's license asks to publish beside it; `docker buildx imagetools inspect <kernel reference> --format '{{ json .Image.Config.Labels }}'` shows it. Once the packages are public, check that a pull needs no login: `docker logout ghcr.io; docker pull --platform linux/arm64 <reference>`.

## Redirects on pandra.io

`pandra.io` sends the install script's URLs and the schema URLs that Pandra writes to the GitHub release assets with these redirect rules of the zone (Rules, Redirect Rules), each a `302` that drops the query string. Redirect rules run before Cloudflare Access, so they answer a client that has not signed in while Access still protects the site.

| Request path on `pandra.io` | Redirects to |
| --- | --- |
| `/install.sh` | `https://github.com/pandra-io/pandra/releases/latest/download/install.sh` |
| `/<version>/install.sh` (wildcard `/*/install.sh`) | `https://github.com/pandra-io/pandra/releases/download/v<version>/install.sh` |
| `/schemas/config/v0.schema.json` | `https://github.com/pandra-io/pandra/releases/latest/download/config.schema.json` |
| `/schemas/agent-definition/v0.schema.json` | `https://github.com/pandra-io/pandra/releases/latest/download/agent-definition.schema.json` |
| `/schemas/guild/v0.schema.json` | `https://github.com/pandra-io/pandra/releases/latest/download/guild.schema.json` |
| `/schemas/quest/v0.schema.json` | `https://github.com/pandra-io/pandra/releases/latest/download/quest.schema.json` |
| `/schemas/agent-package/0.1.0.schema.json` | `https://github.com/pandra-io/pandra/releases/latest/download/agent-package.schema.json` |

While prereleases are the only releases, the rules for `/install.sh` and the five schema URLs point at the newest prerelease's assets, `https://github.com/pandra-io/pandra/releases/download/v<prerelease>/<asset>`, instead, because `releases/latest` ignores prereleases. The first release, `0.1.0`, points them back at the table's targets after it is published and before the checks of step 6 in [Each release](#each-release).

## Each release

For each release `X.Y.Z`:

1. Set `[workspace.package] version` in `Cargo.toml` to `X.Y.Z`. For the first release, also remove the preview notes that name the newest prerelease (`0.1.0-rc.N`) from `docs/README.md`, `docs/installation.md`, and `docs/automate/ai-agents.md` and the status banner in `docs/.vitepress/theme/components/StatusBanner.vue`, and change Cloudflare Access so that it protects only the previews' Version URLs and no longer `pandra.io`. Commit it through a pull request into `main`, then tag the merged commit `vX.Y.Z` (signed) and push the tag, which starts `release.yml`.
2. Approve `guest-push` and then `release` in the `release` environment when each waits. Download `release-assets` (`gh run download <run-id> -n release-assets`) and check them:
   - list each archive: `tar -tzf pandra-<target>.tar.gz` shows `pandra-<target>/pandra`, `LICENSE`, and `README.md`;
   - install with the unchanged `install.sh`, with `PANDRA_TEST_RELEASE` set to the downloaded directory and a fake `curl` on `PATH` that copies `$PANDRA_TEST_RELEASE/<archive>` to its `--output` path (the one in `crates/pandra-cli/tests/it/dist.rs`);
   - compare each `*.schema.json` with `pandra schema <name>` of the x86_64 Linux binary;
   - verify each archive and `install.sh` with the `gh attestation verify` command of `docs/installation.md`, and `cmp` them with the draft's assets (`gh release download vX.Y.Z --dir draft`).

   If the run fails in a way a re-run cannot fix, release the next patch version from a new tag. Delete any draft a failed `release` job left before re-running it.

   The first time, make the `pandra-guest` package public. Every time, before publishing the draft, check that `docker logout ghcr.io; docker pull --platform linux/arm64 <reference>` exits 0 for the guest image's reference by digest, which the summary of the run's `guest-push` job shows and the builds pinned. If `pandra schema --json` of the new binary lists a file-schema `url` that the previous release did not, point the old URL's rule at `https://github.com/pandra-io/pandra/releases/download/v<previous>/<name>.schema.json` and add a rule for the new URL before publishing.
3. Edit the draft's notes, then publish the draft, which makes it immutable. Tick "Set as the latest release" only when `X.Y.Z` is the highest version released so far: `https://pandra.io/install.sh`, the schema URLs, and the image's `X.Y` and `latest` tags follow that mark, so a patch of an older minor must not take it.
4. Approve `publish.yml` in the `release` environment, and watch it finish before publishing another release.
5. On a clean machine, run `curl -fsSL https://pandra.io/X.Y.Z/install.sh | sh`, the checked install of `docs/installation.md` with the same URL, and `docker run --rm ghcr.io/pandra-io/pandra:X.Y.Z version`.
6. Once, after the first release: on a Mac, with a fresh data directory and no `[vm] guest`, run `pandra run REF --backend vm --prompt hi` with the released binary. It pulls the pinned guest and answers.
7. Check the redirects. For the first release, first point the preview's rules back at the table's targets ([Redirects on pandra.io](#redirects-on-pandra-io)). `curl -sSI https://pandra.io/X.Y.Z/install.sh`, and for a release marked latest `curl -sSI https://pandra.io/install.sh`, answer `302` with the `Location` of the table. For each file-schema `url` that `pandra schema --json` of the release marked latest lists, `curl -sSI <url>` answers `302` and `curl -fsSL <url>` prints the same bytes as `pandra schema <name>`. After the first release, also check once that an editor follows the redirect: a `pandra.toml` with its `#:schema` line validates in VS Code with Even Better TOML.

A mistake found after publication is fixed by a patch release, never by an edited asset.

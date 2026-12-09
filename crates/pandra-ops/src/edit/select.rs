//! Selecting what `pandra add` adds from a source: a skill already pinned, a local path, a Git
//! commit, or a download, and choosing among the skills it holds.

use std::path::Path;

use pandra_git::FetchedCommit;
use pandra_package::{Limits, ListedEntry, Listing, Materialized, SkillName, Tree, Untrusted};
use pandra_project::{
    AddInput, ArchiveLimits, ComponentRef, FoundSkill, GitRef, Project, RefHint, SelectError,
    SkillCandidate, Source, archive_kind, check_skill_key, collapse_candidates, find_candidates,
    holds_plugin, holds_plugin_at, list_archive, list_local, pinned_components, read_download,
    read_local_skill, read_members, same_component, select_skills, url_path,
};
use pandra_protocol::{ComponentKind, ErrorCode, GitUrl, Issue};
use pandra_state::{ContentKind, SourceStore};

use crate::net::{Net, naming_source};
use crate::sources::{check_kind, kind_of, parse_sha256_hex, skill_name_of, want_ref};
use crate::{Answer, Choice, Context, Interaction, OpError, Question, Selection};

use super::plugin_add::{resolve_git_ref, shadowed_tag_warning};
use super::{AddRequest, Selected, SelectedFrom, local_source_path};

/// Finds the components `input` holds and selects the ones to add, with their content.
pub(super) async fn select(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    input: &AddInput,
    request: &AddRequest,
    warnings: &mut Vec<Issue>,
) -> Result<SelectedFrom, OpError> {
    match input {
        AddInput::Local { path } => select_local(cx, project, path, request),
        AddInput::Git { url, path, git_ref } => {
            select_git(
                cx,
                net,
                url,
                path.as_deref(),
                git_ref.as_ref(),
                request,
                warnings,
            )
            .await
        }
        AddInput::Https { url, path, sha256 } => {
            select_https(cx, net, url, path.as_deref(), sha256.as_deref(), request).await
        }
    }
}

/// The skill `input` names when `pandra.toml` already declares exactly that source, ref and
/// checksum included, and its pinned content is in the source store: re-adding it needs no
/// network, as only sources not pinned yet do.
pub(super) fn pinned_skill(
    cx: &Context,
    project: &Project,
    input: &AddInput,
    request: &AddRequest,
) -> Result<Option<Selected>, OpError> {
    if request.kind != ComponentKind::Skill {
        return Ok(None);
    }
    let (wanted, ref_hint) = match input {
        AddInput::Git { url, path, git_ref } => (
            Source::Git {
                url: url.clone(),
                path: path.clone(),
                git_ref: None,
            },
            git_ref.as_ref(),
        ),
        AddInput::Https { url, path, sha256 } => (
            Source::Https {
                url: url.clone(),
                path: path.clone(),
                sha256: sha256.clone(),
            },
            None,
        ),
        AddInput::Local { .. } => return Ok(None),
    };
    let same_pin = |source: &Source| match (source, &wanted) {
        (Source::Git { git_ref, .. }, Source::Git { .. }) => match (ref_hint, git_ref) {
            (None, None) => true,
            (Some(RefHint::Explicit(hint)), Some(git_ref)) => hint == git_ref,
            (Some(RefHint::FromReference(name)), Some(git_ref)) => match git_ref {
                GitRef::Tag(value) | GitRef::Branch(value) | GitRef::Rev(value) => value == name,
            },
            _ => false,
        },
        (Source::Https { sha256: a, .. }, Source::Https { sha256: b, .. }) => a == b,
        _ => false,
    };
    let browser_matches = |source: &Source| {
        let Source::Git {
            url,
            path,
            git_ref: Some(declared),
        } = source
        else {
            return false;
        };
        let Source::Git {
            url: wanted_url, ..
        } = &wanted
        else {
            return false;
        };
        let (segments, kind) = match ref_hint {
            Some(RefHint::FromBrowserPath(segments)) => (segments, None),
            Some(RefHint::FromBrowserPathOfKind(kind, segments)) => (segments, Some(kind)),
            _ => return false,
        };
        let ((None, GitRef::Tag(value) | GitRef::Branch(value) | GitRef::Rev(value))
        | (Some(pandra_project::RefKind::Tag), GitRef::Tag(value))
        | (Some(pandra_project::RefKind::Branch), GitRef::Branch(value))) = (kind, declared)
        else {
            return false;
        };
        url.identity_key() == wanted_url.identity_key()
            && (1..=segments.len()).any(|split| {
                *value == segments[..split].join("/")
                    && path.as_deref().unwrap_or("") == segments[split..].join("/")
            })
    };
    let matches = pinned_components(project.definition(), project.lockfile())
        .into_iter()
        .filter(|(component, source, _)| {
            matches!(component, ComponentRef::Skill { .. })
                && ((same_component(source, &wanted) && same_pin(source))
                    || browser_matches(source))
        })
        .collect::<Vec<_>>();
    let [(ComponentRef::Skill { name }, source, Some(pin))] = matches.as_slice() else {
        return Ok(None);
    };
    if !has_current_skill_pin(project, name, source) {
        return Ok(None);
    }
    let store = SourceStore::open(cx.dirs());
    let Some(content) = store.get(&pin.digest, ContentKind::Dir, &Limits::default())? else {
        return Ok(None);
    };
    check_cached(project, name, &content, &request.skills)?;
    Ok(Some(Selected {
        source: (*source).clone(),
        content: Some(content),
        revision: pin.revision.clone(),
        name: Some(name.clone()),
    }))
}

/// Checks a cached skill as fetched content is checked: its name must be the key of the table
/// `name`, and `selectors`, when given, must select it.
fn check_cached(
    project: &Project,
    name: &SkillName,
    content: &Materialized,
    selectors: &[String],
) -> Result<(), OpError> {
    let found = skill_of(content);
    let table = project
        .definition()
        .skills()
        .iter()
        .find(|skill| skill.name == *name);
    if let (Ok(found), Some(table)) = (&found, table) {
        check_skill_key(name, &found.name, table.location)?;
    }
    if !selectors.is_empty() {
        let candidate = SkillCandidate {
            path: String::new(),
            found,
        };
        select_skills(&[candidate], selectors).map_err(|error| skill_select_error(&error))?;
    }
    Ok(())
}

/// Whether the lockfile's entry for the skill `name` pins `source` at the ref or checksum
/// `pandra.toml` declares, so that a pin left by an earlier ref or another source is never taken
/// for the declared one.
fn has_current_skill_pin(project: &Project, name: &SkillName, source: &Source) -> bool {
    project.lockfile().is_some_and(|lockfile| {
        lockfile.skills.iter().any(|entry| {
            entry.name == *name
                && same_component(&entry.source, source)
                && match (&entry.source, source) {
                    (Source::Git { git_ref: a, .. }, Source::Git { git_ref: b, .. }) => a == b,
                    (Source::Https { sha256: a, .. }, Source::Https { sha256: b, .. }) => a == b,
                    _ => false,
                }
        })
    })
}

/// Selects from a local source: a skill directory or the skills below it, or a file.
fn select_local(
    cx: &Context,
    project: &Project,
    path: &Path,
    request: &AddRequest,
) -> Result<SelectedFrom, OpError> {
    let written = local_source_path(project.dir(), path);
    // A candidate in the project directory itself is joined to no directory.
    let base = (written != ".").then_some(written.as_str());
    if request.kind != ComponentKind::Skill {
        if !path.is_file() {
            return Err(OpError::new(
                ErrorCode::SourceInvalid,
                format!("{} is not a file", Untrusted(&written)),
            ));
        }
        return Ok(SelectedFrom::plain(vec![Selected {
            source: Source::Local { path: written },
            content: None,
            revision: None,
            name: None,
        }]));
    }
    let mut budget = cx.read_budget();
    let listing = list_local(path, cx.env_vars(), &mut budget)?;
    // The local listing holds only directories and `SKILL.md` files, so the manifests are
    // looked up on disk.
    let holds_plugin = holds_plugin_at(path) || holds_plugin(&listing);
    let mut candidates = Vec::new();
    for candidate in find_candidates(&listing) {
        cx.cancel().check()?;
        let root = if candidate.is_empty() {
            path.to_path_buf()
        } else {
            path.join(&candidate)
        };
        let mut budget = cx.read_budget();
        let found = read_local_skill(&root, cx.env_vars(), &mut budget)
            .map(|(name, tree)| found_skill(name, &tree))
            .map_err(|error| error.to_string());
        candidates.push(SkillCandidate {
            path: candidate,
            found,
        });
    }
    let chosen = choose(cx, candidates, request, &written)?;
    let components = chosen
        .into_iter()
        .map(|candidate| Selected {
            source: Source::Local {
                path: join(base, &candidate.path).unwrap_or_else(|| written.clone()),
            },
            content: None,
            revision: None,
            name: candidate.found.ok().map(|found| found.name),
        })
        .collect();
    Ok(SelectedFrom {
        components,
        holds_plugin,
    })
}

/// Selects from a Git repository at the commit its ref names now, listing the refs once.
async fn select_git(
    cx: &Context,
    net: &Net<'_>,
    url: &GitUrl,
    path: Option<&str>,
    git_ref: Option<&RefHint>,
    request: &AddRequest,
    warnings: &mut Vec<Issue>,
) -> Result<SelectedFrom, OpError> {
    let limits = Limits::default();
    let source_shown = url.as_written().to_owned();
    let named = |error: OpError| naming_source(error, &source_shown);
    let resolved = resolve_git_ref(cx, net, url, path, git_ref).await?;
    warnings.extend(resolved.shadowed_tag.as_deref().map(shadowed_tag_warning));
    let (git_ref, path, commit) = (resolved.git_ref, resolved.path, resolved.commit);
    let fetcher = net.fetcher();
    // A pinned commit needs no fallback, and the default branch is never one.
    let fallback = match &git_ref {
        Some(GitRef::Tag(_) | GitRef::Branch(_)) => Some(want_ref(git_ref.as_ref())?),
        _ => None,
    };
    let commit_read = fetcher
        .fetch(url, &commit, fallback.as_ref())
        .await
        .map_err(|error| named(error.into()))?;
    let make_source = |path: Option<String>| Source::Git {
        url: url.clone(),
        path,
        git_ref: git_ref.clone(),
    };
    if request.kind != ComponentKind::Skill {
        let content = commit_read
            .select(path.as_deref(), &limits)
            .map_err(|error| named(error.into()))?;
        let source = make_source(path.clone());
        check_kind(kind_of(request.kind), &content, &Source::shown(&source))?;
        return Ok(SelectedFrom::plain(vec![Selected {
            source,
            content: Some(content),
            revision: Some(commit),
            name: None,
        }]));
    }
    let listing = commit_read
        .list(path.as_deref())
        .map_err(|error| named(error.into()))?;
    let holds_plugin = holds_plugin(&listing);
    let candidates = git_candidates(cx, &commit_read, path.as_deref(), &listing, &limits)?;
    let chosen = choose(cx, candidates, request, &source_shown)?;
    let mut selected = Vec::new();
    for candidate in chosen {
        let full = join(path.as_deref(), &candidate.path);
        let content = commit_read
            .select(full.as_deref(), &limits)
            .map_err(|error| named(error.into()))?;
        selected.push(Selected {
            source: make_source(full),
            content: Some(content),
            revision: Some(commit.clone()),
            name: candidate.found.ok().map(|found| found.name),
        });
    }
    Ok(SelectedFrom {
        components: selected,
        holds_plugin,
    })
}

/// Selects from an HTTPS download: a file, or skills in an archive.
async fn select_https(
    cx: &Context,
    net: &Net<'_>,
    url: &str,
    path: Option<&str>,
    sha256: Option<&str>,
    request: &AddRequest,
) -> Result<SelectedFrom, OpError> {
    let limits = Limits::default();
    let path = path.map(str::to_owned);
    let sha256 = sha256.map(str::to_owned);
    cx.emit(pandra_protocol::Event::Progress {
        phase: pandra_protocol::Phase::Fetching,
        subject: Some(url.to_owned()),
    });
    let expected = sha256.as_deref().map(parse_sha256_hex).transpose()?;
    let bytes = net
        .download(url, expected)
        .await
        .map_err(|error| naming_source(error, url))?;
    let url_path = url_path(url);
    let make_source = |path: Option<String>| Source::Https {
        url: url.to_owned(),
        path,
        sha256: sha256.clone(),
    };
    let archive = ArchiveLimits::default();
    let read = |member: Option<&str>| {
        read_download(&bytes, url_path, member, &archive, &limits)
            .map_err(|error| naming_source(error.into(), url))
    };
    let kind = archive_kind(url_path);
    if request.kind != ComponentKind::Skill || kind.is_none() {
        let content = read(path.as_deref())?;
        let source = make_source(path.clone());
        let name = check_kind(kind_of(request.kind), &content, &Source::shown(&source))?;
        return Ok(SelectedFrom::plain(vec![Selected {
            source,
            content: Some(content),
            revision: None,
            name,
        }]));
    }
    let kind = kind.expect("an archive");
    let listing =
        list_archive(&bytes, kind, &archive).map_err(|error| naming_source(error.into(), url))?;
    let listing = under(&listing, path.as_deref());
    let holds_plugin = holds_plugin(&listing);
    let paths = find_candidates(&listing);
    let members = paths
        .iter()
        .map(|candidate| join(path.as_deref(), candidate).unwrap_or_default())
        .collect::<Vec<_>>();
    let contents = read_members(&bytes, url_path, &members, &archive, &limits)
        .map_err(|error| naming_source(error.into(), url))?;
    let mut kept = std::collections::BTreeMap::new();
    let mut candidates = Vec::new();
    for (candidate, result) in paths.into_iter().zip(contents) {
        cx.cancel().check()?;
        let found = match result {
            Ok(content) => {
                let found = skill_of(&content);
                if found.is_ok() {
                    kept.insert(candidate.clone(), content);
                }
                found
            }
            Err(error) => Err(error.to_string()),
        };
        candidates.push(SkillCandidate {
            path: candidate,
            found,
        });
    }
    let chosen = choose(cx, candidates, request, url)?;
    let mut selected = Vec::new();
    for candidate in chosen {
        let full = join(path.as_deref(), &candidate.path);
        let content = kept
            .remove(&candidate.path)
            .expect("chosen candidate has content");
        selected.push(Selected {
            source: make_source(full),
            content: Some(content),
            revision: None,
            name: candidate.found.ok().map(|found| found.name),
        });
    }
    Ok(SelectedFrom {
        components: selected,
        holds_plugin,
    })
}

/// The skill candidates of a fetched commit's listing below `base`.
fn git_candidates(
    cx: &Context,
    fetched: &FetchedCommit,
    base: Option<&str>,
    listing: &Listing,
    limits: &Limits,
) -> Result<Vec<SkillCandidate>, OpError> {
    find_candidates(listing)
        .into_iter()
        .map(|candidate| {
            cx.cancel().check()?;
            let full = join(base, &candidate);
            let found = match fetched.select(full.as_deref(), limits) {
                Ok(content) => skill_of(&content),
                Err(error) => Err(error.to_string()),
            };
            Ok(SkillCandidate {
                path: candidate,
                found,
            })
        })
        .collect()
}

/// The skill `content` is, or why it is not one.
fn skill_of(content: &Materialized) -> Result<FoundSkill, String> {
    let Materialized::Dir(tree) = content else {
        return Err("it is a file".to_owned());
    };
    Ok(found_skill(skill_name_of(tree)?, tree))
}

fn found_skill(name: SkillName, tree: &Tree) -> FoundSkill {
    FoundSkill {
        name,
        digest: tree.digest(),
    }
}

/// Chooses the candidates to add: those `selectors` name; else the only valid one; else on a
/// terminal, the ones the person picks; otherwise an error listing them.
fn choose(
    cx: &Context,
    candidates: Vec<SkillCandidate>,
    request: &AddRequest,
    source: &str,
) -> Result<Vec<SkillCandidate>, OpError> {
    let selectors = &request.skills;
    let candidates = collapse_candidates(candidates);
    let listed = || -> String {
        candidates
            .iter()
            .map(|candidate| {
                let path = if candidate.path.is_empty() {
                    "."
                } else {
                    candidate.path.as_str()
                };
                // Each entry is escaped alone, so a long listing is never cut short.
                match &candidate.found {
                    Ok(found) => format!("{} ({})", found.name, Untrusted(path)),
                    Err(reason) => format!("{} (not a valid skill: {reason})", Untrusted(path)),
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !selectors.is_empty() {
        return select_skills(&candidates, selectors)
            .map(|chosen| chosen.into_iter().cloned().collect())
            .map_err(|error| skill_select_error(&error));
    }
    let valid: Vec<&SkillCandidate> = candidates.iter().filter(|c| c.found.is_ok()).collect();
    match valid.as_slice() {
        // With no candidate at all, there is nothing to list after the source.
        [] if candidates.is_empty() => Err(OpError::new(
            ErrorCode::SkillNotFound,
            format!("{} holds no skill", Untrusted(source)),
        )),
        [] => Err(OpError::new(
            ErrorCode::SkillNotFound,
            format!(
                "{} holds no skill; found: {}",
                Untrusted(source),
                listed()
            ),
        )),
        [one] => Ok(vec![(*one).clone()]),
        _ if cx.interaction() == Interaction::Terminal => {
            let choices = valid
                .iter()
                .map(|candidate| Choice {
                    cells: vec![
                        candidate
                            .found
                            .as_ref()
                            .map_or_default(|found| found.name.to_string()),
                        candidate.path.clone(),
                    ],
                })
                .collect();
            let answer = cx.prompter().ask(&Question::Select {
                message: format!("Which skills of {} to add?", Untrusted(source)),
                header: vec!["NAME".to_owned(), "PATH".to_owned()],
                choices,
                selection: Selection::Many,
                cuttable: vec![0, 1],
                checked: Vec::new(),
                kept: 0,
            })?;
            match answer {
                Answer::Selected(indices) if !indices.is_empty() => Ok(indices
                    .into_iter()
                    .filter_map(|index| valid.get(index).map(|c| (*c).clone()))
                    .collect()),
                _ => Err(OpError::new(ErrorCode::Interrupted, "no skill was chosen")),
            }
        }
        _ => Err(OpError::new(
            ErrorCode::SkillAmbiguous,
            format!(
                "{} holds several skills; choose with --skill: {}",
                Untrusted(source),
                listed()
            ),
        )
        .with_details(serde_json::json!({
            "skills": valid
                .iter()
                .filter_map(|candidate| {
                    let found = candidate.found.as_ref().ok()?;
                    Some(serde_json::json!({ "name": found.name.to_string(), "path": candidate.path }))
                })
                .collect::<Vec<_>>(),
        }))),
    }
}

fn skill_select_error(error: &SelectError) -> OpError {
    let code = match error {
        // Skill discovery never reports a missing base or prompt.
        SelectError::NotFound { .. } | SelectError::NoBase | SelectError::NoPrompt => {
            ErrorCode::SkillNotFound
        }
        SelectError::Ambiguous { .. } => ErrorCode::SkillAmbiguous,
    };
    OpError::new(code, error.to_string())
}

/// The entries of `listing` below `base`, relative to it.
fn under(listing: &Listing, base: Option<&str>) -> Listing {
    let Some(base) = base else {
        return listing.clone();
    };
    let prefix = format!("{base}/");
    Listing {
        entries: listing
            .entries
            .iter()
            .filter_map(|entry| {
                entry.path.strip_prefix(&prefix).map(|path| ListedEntry {
                    path: path.to_owned(),
                    kind: entry.kind,
                })
            })
            .collect(),
    }
}

/// `candidate` below `base`, or `base` for the candidate `""`.
fn join(base: Option<&str>, candidate: &str) -> Option<String> {
    match (base, candidate) {
        (base, "") => base.map(str::to_owned),
        (None, candidate) => Some(candidate.to_owned()),
        (Some(base), candidate) => Some(format!("{base}/{candidate}")),
    }
}

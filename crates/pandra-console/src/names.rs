//! The short names lists, titles, and the bottom line give agents.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};

/// A segment of an identity or a name, and the slashes between it and the segment after it,
/// which are empty for the last; a short name shows them as written, so `acme//dir` and
/// `acme/dir` read apart.
type Element<'a> = (&'a str, &'a str);

/// The name each of `rows`, a name and the identity it stands for, shows in one list: its name,
/// or, where rows of other identities show the same name, the shortest end of its identity that
/// tells it from every other row's shown name, as lazygit's `getUniqueNamesFromPaths` names two
/// worktrees of one name, such as `acme/reviewer` and `other/reviewer`, or `python-reviewer` and
/// `rust-reviewer` for two agents whose manifests both say `reviewer`. An identity is read in
/// segments between its slashes, and an end keeps its slashes as written. Rows of one identity,
/// such as two tags of an agent, keep one name.
///
/// Each name's identities first take the end that tells them from each other, found by one sort;
/// an end that then reads as another row's shown name grows one segment at a time, each step a
/// lookup in a tree of the ends, so the work grows with the identities' total length, never with
/// the square of a depth.
pub(crate) fn short_names(rows: &[(&str, &str)]) -> Vec<String> {
    let mut identities: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for &(name, identity) in rows {
        identities.entry(name).or_default().insert(identity);
    }
    let mut ends = Ends::default();
    for (&name, shared) in &identities {
        if shared.len() == 1 {
            // A name that stays holds its place and never moves.
            ends.add(elements(name), None);
            continue;
        }
        for (identity, kept) in apart(shared) {
            ends.add_identity(identity, kept);
        }
    }
    ends.settle();
    rows.iter()
        .map(|&(name, identity)| match ends.shown(identity) {
            Some(end) if identities[name].len() > 1 => end,
            _ => name.to_owned(),
        })
        .collect()
}

/// For each of `shared`, the identities of one name, how many of its elements from its end tell
/// it from the others: one more than the most it shares with any of them, which a sort by the
/// elements from the end puts beside it.
fn apart<'a>(shared: &BTreeSet<&'a str>) -> Vec<(&'a str, usize)> {
    let mut sorted: Vec<(Vec<Element<'a>>, &'a str)> = shared
        .iter()
        .map(|&identity| (elements(identity), identity))
        .collect();
    sorted.sort_unstable();
    sorted
        .iter()
        .enumerate()
        .map(|(at, (reversed, identity))| {
            let common = |other: &(Vec<Element<'a>>, &'a str)| {
                reversed
                    .iter()
                    .zip(&other.0)
                    .take_while(|(one, two)| one == two)
                    .count()
            };
            let before = at.checked_sub(1).and_then(|before| sorted.get(before));
            let most = before
                .into_iter()
                .chain(sorted.get(at + 1))
                .map(common)
                .max()
                .unwrap_or_default();
            (*identity, (most + 1).min(reversed.len()))
        })
        .collect()
}

/// The ends rows show, as nodes of a tree of elements from the end, so that two ends that read
/// alike are one node.
#[derive(Default)]
struct Ends<'a> {
    /// The node each element leads to from a node; the root is 0.
    tree: HashMap<(usize, Element<'a>), usize>,
    /// Each occupant's elements from the end, the node each depth of them reaches, how many of
    /// them it shows, and whether it can show more: a name that stays cannot.
    elements: Vec<Vec<Element<'a>>>,
    path: Vec<Vec<usize>>,
    depth: Vec<usize>,
    movable: Vec<bool>,
    /// The occupant of each identity that names take ends of.
    of: BTreeMap<&'a str, usize>,
}

impl<'a> Ends<'a> {
    /// Adds an occupant showing `elements` whole, or the first `kept` of them, which may grow.
    fn add(&mut self, elements: Vec<Element<'a>>, kept: Option<usize>) -> usize {
        let mut node = 0;
        let mut path = Vec::with_capacity(elements.len());
        for &element in &elements {
            let next = self.tree.len() + 1;
            node = *self.tree.entry((node, element)).or_insert(next);
            path.push(node);
        }
        self.depth.push(kept.unwrap_or(elements.len()));
        self.movable.push(kept.is_some());
        self.elements.push(elements);
        self.path.push(path);
        self.path.len() - 1
    }

    /// Adds `identity`, which shows its first `kept` elements from the end, or more where another
    /// name of it already needs more.
    fn add_identity(&mut self, identity: &'a str, kept: usize) {
        if let Some(&occupant) = self.of.get(identity) {
            self.depth[occupant] = self.depth[occupant].max(kept);
        } else {
            let occupant = self.add(elements(identity), Some(kept));
            self.of.insert(identity, occupant);
        }
    }

    /// Grows each end that reads as another occupant's, one element at a time, until no two read
    /// alike or none of them can grow.
    fn settle(&mut self) {
        let mut at: HashMap<usize, Vec<usize>> = HashMap::new();
        for occupant in 0..self.path.len() {
            if let Some(&node) = self.depth[occupant]
                .checked_sub(1)
                .and_then(|depth| self.path[occupant].get(depth))
            {
                at.entry(node).or_default().push(occupant);
            }
        }
        let mut crowded: Vec<usize> = at
            .iter()
            .filter(|(_, here)| here.len() > 1)
            .map(|(&node, _)| node)
            .collect();
        while let Some(node) = crowded.pop() {
            let here = at.remove(&node).unwrap_or_default();
            if here.len() < 2 {
                at.insert(node, here);
                continue;
            }
            let (go, stay): (Vec<usize>, Vec<usize>) = here.into_iter().partition(|&occupant| {
                self.movable[occupant] && self.depth[occupant] < self.path[occupant].len()
            });
            at.insert(node, stay);
            for occupant in go {
                let next = self.path[occupant][self.depth[occupant]];
                self.depth[occupant] += 1;
                let there = at.entry(next).or_default();
                there.push(occupant);
                if there.len() > 1 {
                    crowded.push(next);
                }
            }
        }
    }

    /// The end `identity` shows, its slashes as written; `None` for an identity no name takes an
    /// end of, or one without a segment.
    fn shown(&self, identity: &str) -> Option<String> {
        let &occupant = self.of.get(identity)?;
        let kept = &self.elements[occupant][..self.depth[occupant]];
        let (first, rest) = kept.split_first()?;
        let mut end = String::new();
        for (segment, slashes) in rest.iter().rev() {
            end.push_str(segment);
            end.push_str(slashes);
        }
        end.push_str(first.0);
        Some(end)
    }
}

/// The elements of `text` from its end: each segment between slashes and the slashes after it.
fn elements(text: &str) -> Vec<Element<'_>> {
    let mut elements = Vec::new();
    let mut end = text.trim_end_matches('/').len();
    while end > 0 {
        let head = &text[..end];
        let start = head.rfind('/').map_or(0, |slash| slash + 1);
        let slashes = &text[end..text[end..]
            .find(|c| c != '/')
            .map_or(text.len(), |at| end + at)];
        elements.push((&text[start..end], slashes));
        end = head[..start].trim_end_matches('/').len();
    }
    // The last segment's slashes, a trailing slash, are not shown.
    if let Some(last) = elements.first_mut() {
        last.1 = "";
    }
    elements
}

//! The colours of the branch lines: every branch has its own, chosen by its name, so that it
//! stays the same from one log to the next.

use super::*;

/// The parent of a commit that is not loaded.
pub(super) const NOT_LOADED: usize = usize::MAX;

/// Which branch gives a stretch that several branches share its colour, and which head is laid
/// out first. A remote-tracking branch therefore wins over its local counterpart.
const ORIGIN_TRUNK_RANK: u8 = 0;
const REMOTE_RANK: u8 = 1;
const TRUNK_RANK: u8 = 2;
const LOCAL_RANK: u8 = 3;
const TAG_RANK: u8 = 4;
const HEAD_RANK: u8 = 5;

/// A commit as the colouring sees it.
pub(super) struct ColoredCommit<'a> {
    pub sha: Oid,
    pub decorations: &'a [SharedString],
    /// Rows of the parents, [`NOT_LOADED`] for those that are not there yet.
    pub parents: &'a [usize],
}

#[derive(Clone, Copy)]
struct Reference<'a> {
    rank: u8,
    name: &'a str,
}

impl<'a> Reference<'a> {
    fn new(name: &'a str, remotes: &HashSet<String>) -> Self {
        let is_remote = name
            .split('/')
            .next()
            .is_some_and(|remote| remotes.contains(remote));
        let rank = if name.starts_with("tag: ") {
            TAG_RANK
        } else if name == "HEAD" {
            HEAD_RANK
        } else if is_remote {
            if name == "origin/main" || name == "origin/master" {
                ORIGIN_TRUNK_RANK
            } else {
                REMOTE_RANK
            }
        } else if name == "main" || name == "master" {
            TRUNK_RANK
        } else {
            LOCAL_RANK
        };
        Self { rank, name }
    }

    fn outranks(&self, other: &Self) -> bool {
        (self.rank, self.name) < (other.rank, other.name)
    }

    fn is_branch(&self) -> bool {
        self.rank != TAG_RANK && self.rank != HEAD_RANK
    }

    /// The order of the heads, which ignores the case of names.
    fn order(&self) -> (u8, String) {
        (self.rank, self.name.to_lowercase())
    }
}

fn references<'a>(
    decorations: &'a [SharedString],
    remotes: &'a HashSet<String>,
) -> impl Iterator<Item = Reference<'a>> {
    decorations
        .iter()
        .flat_map(|decoration| match decoration.strip_prefix("HEAD -> ") {
            Some(branch) => [Some("HEAD"), Some(branch)],
            None => [Some(decoration.as_ref()), None],
        })
        .flatten()
        .filter(|name| !name.starts_with("refs/"))
        .map(|name| Reference::new(name, remotes))
}

/// Java's `String.hashCode`, which is the colour of a branch's name.
pub(super) fn java_hash(text: &str) -> i32 {
    text.encode_utf16().fold(0i32, |hash, unit| {
        hash.wrapping_mul(31).wrapping_add(unit as i32)
    })
}

/// The number picks a hue; saturation and brightness are always the same.
pub(super) fn lane_rgb(id: i32) -> (u8, u8, u8) {
    // The products wrap at 32 bits, as they do in Java.
    let channel = |factor: i32, offset: i64| {
        ((i64::from(id.wrapping_mul(factor)) + offset) % 100).abs() as f64 + 70.
    };
    let (red, green, blue) = (channel(200, 30), channel(130, 50), channel(90, 100));
    let max = red.max(green).max(blue);
    let delta = max - red.min(green).min(blue);
    let mut hue = if delta == 0. {
        0.
    } else if max == red {
        (green - blue) / delta / 6.
    } else if max == green {
        (2. + (blue - red) / delta) / 6.
    } else {
        (4. + (red - green) / delta) / 6.
    };
    if hue < 0. {
        hue += 1.;
    }
    let (saturation, brightness) = (0.6, 0.6);
    let sector = hue * 6.;
    let fraction = sector - sector.floor();
    let low = brightness * (1. - saturation);
    let falling = brightness * (1. - saturation * fraction);
    let rising = brightness * (1. - saturation * (1. - fraction));
    let (red, green, blue) = match sector.floor() as u32 % 6 {
        0 => (brightness, rising, low),
        1 => (falling, brightness, low),
        2 => (low, brightness, rising),
        3 => (low, falling, brightness),
        4 => (rising, low, brightness),
        _ => (brightness, low, falling),
    };
    let byte = |value: f64| (value * 255.).round() as u8;
    (byte(red), byte(green), byte(blue))
}

pub(super) fn lane_color(id: i32) -> Hsla {
    let (red, green, blue) = lane_rgb(id);
    gpui::Rgba {
        r: f32::from(red) / 255.,
        g: f32::from(green) / 255.,
        b: f32::from(blue) / 255.,
        a: 1.,
    }
    .into()
}

pub(super) struct ColorIds {
    /// The colour of each commit.
    commits: Vec<i32>,
    /// The number of the walk that reached each commit first.
    walks: Vec<usize>,
}

impl ColorIds {
    pub(super) fn commit(&self, row: usize) -> i32 {
        self.commits.get(row).copied().unwrap_or_default()
    }

    /// A line has the colour of its end that a later walk reached, so the line into a fork has
    /// the colour of the branch that forked.
    pub(super) fn line(&self, child: usize, parent: usize) -> i32 {
        if self.walks.get(child) >= self.walks.get(parent) {
            self.commit(child)
        } else {
            self.commit(parent)
        }
    }
}

/// Colours the commits, which come children first.
///
/// The heads (tips and referenced commits) are walked depth first in the order of their
/// branches. A commit takes the colour of the best branch whose first parents lead to it, if
/// that one outranks the branch of the walk; else that of the walk's branch; and a side line
/// without a branch that of its walk's number.
pub(super) fn color_ids(commits: &[ColoredCommit], remotes: &HashSet<String>) -> ColorIds {
    let count = commits.len();
    let mut containing: Vec<Option<Reference>> = vec![None; count];
    let mut has_child = vec![false; count];
    let mut head_branches: Vec<Option<Reference>> = vec![None; count];
    for (row, commit) in commits.iter().enumerate() {
        let mut best = containing.get(row).copied().flatten();
        for reference in references(commit.decorations, remotes).filter(Reference::is_branch) {
            if let Some(slot) = head_branches.get_mut(row)
                && slot.is_none_or(|current| reference.order() < current.order())
            {
                *slot = Some(reference);
            }
            // A remote's symbolic `HEAD` is no branch of its own.
            if !reference.name.ends_with("/HEAD")
                && best.is_none_or(|current| reference.outranks(&current))
            {
                best = Some(reference);
            }
        }
        if let Some(slot) = containing.get_mut(row) {
            *slot = best;
        }
        if let Some(best) = best
            && let Some(slot) = commit
                .parents
                .first()
                .and_then(|&parent| containing.get_mut(parent))
            && slot.is_none_or(|current| best.outranks(&current))
        {
            *slot = Some(best);
        }
        for &parent in commit.parents {
            if let Some(slot) = has_child.get_mut(parent) {
                *slot = true;
            }
        }
    }

    let mut heads = commits
        .iter()
        .enumerate()
        .filter(|(row, commit)| {
            !commit.decorations.is_empty() || has_child.get(*row) == Some(&false)
        })
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    heads.sort_by_cached_key(|&row| {
        commits
            .get(row)
            .and_then(|commit| {
                references(commit.decorations, remotes)
                    .map(|reference| reference.order())
                    .min()
                    .or_else(|| Some((HEAD_RANK, commit.sha.to_string())))
            })
            .unwrap_or_default()
    });

    // Walk numbers grow with every dead end; the heads that start a walk are kept in order.
    let mut walks = vec![0; count];
    let mut walk_heads: Vec<(usize, usize)> = Vec::new();
    let mut current = 1;
    let mut stack = Vec::new();
    for head in heads {
        if walks.get(head) != Some(&0) {
            continue;
        }
        walk_heads.push((current, head));
        stack.push(head);
        while let Some(&row) = stack.last() {
            let first_visit = walks.get(row) == Some(&0);
            if first_visit && let Some(walk) = walks.get_mut(row) {
                *walk = current;
            }
            let next = commits.get(row).and_then(|commit| {
                commit
                    .parents
                    .iter()
                    .copied()
                    .find(|&parent| walks.get(parent) == Some(&0))
            });
            match next {
                Some(parent) => stack.push(parent),
                None => {
                    if first_visit {
                        current += 1;
                    }
                    stack.pop();
                }
            }
        }
    }

    let colors = walks
        .iter()
        .enumerate()
        .map(|(row, &walk)| {
            let (head_walk, head) = walk_heads
                .partition_point(|&(head_walk, _)| head_walk <= walk)
                .checked_sub(1)
                .and_then(|index| walk_heads.get(index))
                .copied()
                .unwrap_or_default();
            let head_branch = head_branches.get(head).copied().flatten();
            if let Some(containing) = containing.get(row).copied().flatten()
                && head_branch.is_none_or(|branch| containing.outranks(&branch))
            {
                java_hash(containing.name)
            } else if head_walk != walk {
                walk as i32
            } else {
                head_branch.map_or(0, |branch| java_hash(branch.name))
            }
        })
        .collect();
    ColorIds {
        commits: colors,
        walks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(byte: u8) -> Oid {
        Oid::from_bytes(&[byte; 20]).expect("20 bytes make an id")
    }

    /// Commits as (parents, decorations), children first.
    fn colors(commits: &[(&[usize], &[&str])]) -> ColorIds {
        let decorations = commits
            .iter()
            .map(|(_, names)| {
                names
                    .iter()
                    .map(|name| SharedString::from(name.to_string()))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let colored = commits
            .iter()
            .zip(&decorations)
            .enumerate()
            .map(|(row, ((parents, _), decorations))| ColoredCommit {
                sha: oid(row as u8 + 1),
                decorations,
                parents,
            })
            .collect::<Vec<_>>();
        color_ids(&colored, &HashSet::from_iter(["origin".to_string()]))
    }

    #[test]
    fn colors_are_those_of_the_reference_design() {
        assert_eq!(java_hash("main"), 3343801);
        assert_eq!(java_hash("origin/main"), 1685401346);
        assert_eq!(java_hash("feature/x"), -420504673);
        for (id, rgb) in [
            (0, (116, 153, 61)),
            (1, (61, 138, 153)),
            (2, (87, 61, 153)),
            (3, (61, 84, 153)),
            (4, (61, 153, 130)),
            (5, (116, 61, 153)),
            (6, (61, 61, 153)),
            (7, (61, 153, 61)),
            (8, (74, 153, 61)),
            (-7, (153, 130, 61)),
            (java_hash("main"), (61, 138, 153)),
            (java_hash("origin/main"), (77, 61, 153)),
            (java_hash("feature/x"), (106, 61, 153)),
        ] {
            assert_eq!(lane_rgb(id), rgb, "colour {id}");
        }
    }

    #[test]
    fn a_linear_history_has_one_color() {
        let ids = colors(&[(&[1], &[]), (&[2], &[]), (&[], &[])]);
        assert_eq!([ids.commit(0), ids.commit(1), ids.commit(2)], [0, 0, 0]);
        assert_eq!(ids.line(0, 1), 0);
    }

    #[test]
    fn a_merged_line_has_its_own_color_down_to_the_fork() {
        // The first commit merges the second into the trunk, which forked at the last.
        let ids = colors(&[(&[2, 1], &[]), (&[3], &[]), (&[3], &[]), (&[], &[])]);
        assert_ne!(ids.commit(0), ids.commit(1));
        assert_eq!(ids.line(0, 2), ids.commit(0));
        assert_eq!(ids.line(0, 1), ids.commit(1));
        assert_eq!(ids.line(1, 3), ids.commit(1));
        assert_eq!(ids.line(2, 3), ids.commit(0));
    }

    #[test]
    fn a_branch_keeps_the_color_of_its_name() {
        let ids = colors(&[
            (&[2], &["HEAD -> feature", "tag: v1"]),
            (&[2], &["other"]),
            (&[], &["main"]),
        ]);
        assert_eq!(ids.commit(0), java_hash("feature"));
        assert_eq!(ids.commit(1), java_hash("other"));
        assert_eq!(ids.commit(2), java_hash("main"));
        assert_eq!(ids.line(0, 2), java_hash("feature"));
    }

    #[test]
    fn what_is_pushed_has_the_color_of_the_remote_branch() {
        let ids = colors(&[
            (&[1], &["HEAD -> main"]),
            (&[2], &["origin/main", "origin/HEAD"]),
            (&[], &[]),
        ]);
        assert_eq!(ids.commit(0), java_hash("main"));
        assert_eq!(ids.commit(1), java_hash("origin/main"));
        assert_eq!(ids.commit(2), java_hash("origin/main"));
    }

    #[test]
    fn a_parent_that_is_not_loaded_is_passed_over() {
        let ids = colors(&[(&[NOT_LOADED, 1], &["main"]), (&[NOT_LOADED], &[])]);
        assert_eq!(ids.commit(0), java_hash("main"));
    }

    #[test]
    fn pages_are_coloured_as_one_log() {
        let commit = |sha: u8, parents: &[u8], name: Option<&str>| {
            Arc::new(InitialGraphCommitData {
                sha: oid(sha),
                parents: parents.iter().map(|&parent| oid(parent)).collect(),
                ref_names: name
                    .map(|name| SharedString::from(name.to_string()))
                    .into_iter()
                    .collect(),
            })
        };
        let mut data = GraphData::new();
        data.add_commits(&[commit(1, &[2], Some("HEAD -> main"))]);
        data.add_commits(&[commit(2, &[], None)]);
        let color = lane_color(java_hash("main"));
        assert!(
            data.commits
                .iter()
                .all(|commit| commit.color.get() == color)
        );
        assert!(data.lines.iter().all(|line| line.color.get() == color));
        assert_eq!(data.lines.len(), 1);
    }
}

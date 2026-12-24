//! Coverage data as the views need it: the directory tree, percentages and line states.

use crate::{CoverageSuite, LineCoverage};
use std::cmp::Ordering;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CoverageNode {
    pub path: PathBuf,
    pub name: String,
    pub is_directory: bool,
    pub children: Vec<CoverageNode>,
    pub lines: Counts,
    pub branches: Counts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub covered: u32,
    pub total: u32,
}

impl Counts {
    fn add(&mut self, other: Counts) {
        self.covered = self.covered.saturating_add(other.covered);
        self.total = self.total.saturating_add(other.total);
    }

    /// `None` when there is nothing to cover.
    fn percent(self) -> Option<f64> {
        (self.total > 0).then(|| f64::from(self.covered) * 100. / f64::from(self.total))
    }

    /// `85% (17/20)`: a whole percentage, unless it is below 1.
    pub fn text(self) -> String {
        let Some(percent) = self.percent() else {
            return "n/a".to_string();
        };
        let shown = if percent > 0. && percent < 1. {
            "<1".to_string()
        } else {
            (percent.floor() as u32).to_string()
        };
        format!("{shown}% ({}/{})", self.covered, self.total)
    }
}

pub(crate) fn line_counts(suite: &CoverageSuite) -> Counts {
    let mut counts = Counts::default();
    for file in &suite.files {
        counts.add(Counts {
            covered: file.lines_covered,
            total: file.lines_total,
        });
    }
    counts
}

/// The files of `suite` as a directory tree relative to `root` (files elsewhere under their
/// absolute directories). Chains of directories with a single child are joined, and every
/// directory sums its files. `hide_fully_covered` leaves out files with nothing left to cover
/// and the directories that leaves empty; directories still sum all their files.
pub(crate) fn coverage_tree(
    suite: &CoverageSuite,
    root: &Path,
    hide_fully_covered: bool,
) -> Vec<CoverageNode> {
    let mut top = directory(root.to_path_buf(), String::new());
    for file in &suite.files {
        let inside = file.path.strip_prefix(root).ok();
        let mut base = inside.map_or_else(PathBuf::new, |_| root.to_path_buf());
        let mut node = &mut top;
        let mut at_top = true;
        let mut components = inside.unwrap_or(&file.path).components().peekable();
        while let Some(component) = components.next() {
            base.push(component);
            let name = component.as_os_str().to_string_lossy().into_owned();
            if components.peek().is_none() {
                node.children.push(CoverageNode {
                    path: file.path.clone(),
                    name,
                    is_directory: false,
                    children: Vec::new(),
                    lines: Counts {
                        covered: file.lines_covered,
                        total: file.lines_total,
                    },
                    branches: Counts {
                        covered: file.branches_covered,
                        total: file.branches_total,
                    },
                });
                break;
            }
            if !matches!(component, Component::Normal(_)) {
                continue;
            }
            let name = if at_top && inside.is_none() {
                base.to_string_lossy().into_owned()
            } else {
                name
            };
            at_top = false;
            // The files are sorted, so those of a directory follow each other.
            if node
                .children
                .last()
                .is_none_or(|last| !last.is_directory || last.path != base)
            {
                node.children.push(directory(base.clone(), name));
            }
            let Some(child) = node.children.last_mut() else {
                break;
            };
            node = child;
        }
    }
    sum(&mut top);
    let mut nodes = top.children;
    if hide_fully_covered {
        nodes = with_uncovered(nodes);
    }
    nodes.into_iter().map(join_single_directories).collect()
}

fn directory(path: PathBuf, name: String) -> CoverageNode {
    CoverageNode {
        path,
        name,
        is_directory: true,
        children: Vec::new(),
        lines: Counts::default(),
        branches: Counts::default(),
    }
}

fn sum(node: &mut CoverageNode) {
    for child in &mut node.children {
        if child.is_directory {
            sum(child);
        }
        node.lines.add(child.lines);
        node.branches.add(child.branches);
    }
}

fn with_uncovered(nodes: Vec<CoverageNode>) -> Vec<CoverageNode> {
    nodes
        .into_iter()
        .filter_map(|mut node| {
            if node.is_directory {
                node.children = with_uncovered(node.children);
                (!node.children.is_empty()).then_some(node)
            } else {
                let uncovered = |counts: Counts| counts.covered < counts.total;
                (uncovered(node.lines) || uncovered(node.branches)).then_some(node)
            }
        })
        .collect()
}

fn join_single_directories(mut node: CoverageNode) -> CoverageNode {
    while let [child] = node.children.as_mut_slice()
        && child.is_directory
    {
        let name = format!("{}/{}", node.name, child.name);
        let children = std::mem::take(&mut child.children);
        node.path = std::mem::take(&mut child.path);
        node.name = name;
        node.children = children;
    }
    node.children = node
        .children
        .into_iter()
        .map(join_single_directories)
        .collect();
    node
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SortKey {
    Name,
    Lines,
    Branches,
}

/// Sorts by name (directories first) or by a percentage (files without data last).
pub(crate) fn sort_tree(nodes: &mut [CoverageNode], key: SortKey, ascending: bool) {
    let direction = |ordering: Ordering| {
        if ascending {
            ordering
        } else {
            ordering.reverse()
        }
    };
    let by_name =
        |a: &CoverageNode, b: &CoverageNode| a.name.to_lowercase().cmp(&b.name.to_lowercase());
    let percent = |node: &CoverageNode| match key {
        SortKey::Branches => node.branches.percent(),
        SortKey::Name | SortKey::Lines => node.lines.percent(),
    };
    nodes.sort_by(|a, b| {
        if key == SortKey::Name {
            return b
                .is_directory
                .cmp(&a.is_directory)
                .then_with(|| direction(by_name(a, b)));
        }
        match (percent(a), percent(b)) {
            (Some(a_percent), Some(b_percent)) => {
                direction(a_percent.total_cmp(&b_percent)).then_with(|| by_name(a, b))
            }
            (a_percent, b_percent) => b_percent
                .is_some()
                .cmp(&a_percent.is_some())
                .then_with(|| by_name(a, b)),
        }
    });
    for node in nodes {
        sort_tree(&mut node.children, key, ascending);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineState {
    Covered,
    Partial,
    Uncovered,
}

pub(crate) fn line_state(line: &LineCoverage) -> LineState {
    if line.hits == 0 {
        LineState::Uncovered
    } else if line.partial() {
        LineState::Partial
    } else {
        LineState::Covered
    }
}

/// First and last rows of the stretches of lines that share a state.
pub(crate) fn line_ranges(lines: &[LineCoverage], state: LineState) -> Vec<(u32, u32)> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for line in lines.iter().filter(|line| line_state(line) == state) {
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == line.line => *end = line.line,
            _ => ranges.push((line.line, line.line)),
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FileCoverage;

    fn file(path: &str, lines: (u32, u32), branches: (u32, u32)) -> FileCoverage {
        FileCoverage {
            path: path.into(),
            lines: Vec::new(),
            lines_covered: lines.0,
            lines_total: lines.1,
            branches_covered: branches.0,
            branches_total: branches.1,
        }
    }

    fn suite(mut files: Vec<FileCoverage>) -> CoverageSuite {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        CoverageSuite {
            runner: "t".into(),
            has_branches: true,
            files,
        }
    }

    fn outline(nodes: &[CoverageNode]) -> Vec<String> {
        fn visit(nodes: &[CoverageNode], depth: usize, lines: &mut Vec<String>) {
            for node in nodes {
                let indent = "  ".repeat(depth);
                lines.push(format!("{indent}{} {}", node.name, node.lines.text()));
                visit(&node.children, depth + 1, lines);
            }
        }
        let mut lines = Vec::new();
        visit(nodes, 0, &mut lines);
        lines
    }

    #[test]
    fn percentages_are_whole_unless_tiny() {
        let text = |covered, total| Counts { covered, total }.text();
        assert_eq!(text(17, 20), "85% (17/20)");
        assert_eq!(text(29, 100), "29% (29/100)");
        assert_eq!(text(1, 500), "<1% (1/500)");
        assert_eq!(text(0, 5), "0% (0/5)");
        assert_eq!(text(199, 200), "99% (199/200)");
        assert_eq!(text(0, 0), "n/a");
    }

    #[test]
    fn directories_are_joined_and_summed() {
        let suite = suite(vec![
            file("/p/src/main/java/com/x/A.java", (1, 2), (0, 0)),
            file("/p/src/main/java/com/x/B.java", (3, 3), (1, 2)),
            file("/p/build.rs", (0, 1), (0, 0)),
            file("/opt/lib/c.rs", (2, 2), (0, 0)),
        ]);
        let mut tree = coverage_tree(&suite, Path::new("/p"), false);
        sort_tree(&mut tree, SortKey::Name, true);
        assert_eq!(
            outline(&tree),
            [
                "/opt/lib 100% (2/2)",
                "  c.rs 100% (2/2)",
                "src/main/java/com/x 80% (4/5)",
                "  A.java 50% (1/2)",
                "  B.java 100% (3/3)",
                "build.rs 0% (0/1)",
            ]
        );
        let java = &tree[1];
        assert_eq!(java.path, Path::new("/p/src/main/java/com/x"));
        assert_eq!(
            java.children[0].path,
            Path::new("/p/src/main/java/com/x/A.java")
        );
        assert_eq!(
            java.branches,
            Counts {
                covered: 1,
                total: 2
            }
        );
        assert_eq!(line_counts(&suite).text(), "75% (6/8)");
    }

    #[test]
    fn fully_covered_files_can_be_hidden() {
        let suite = suite(vec![
            file("/p/a/full.rs", (2, 2), (0, 0)),
            file("/p/b/full.rs", (2, 2), (0, 0)),
            file("/p/b/half.rs", (1, 2), (0, 0)),
            file("/p/b/branch.rs", (2, 2), (1, 2)),
            file("/p/b/empty.rs", (0, 0), (0, 0)),
        ]);
        assert_eq!(
            outline(&coverage_tree(&suite, Path::new("/p"), true)),
            [
                "b 83% (5/6)",
                "  branch.rs 100% (2/2)",
                "  half.rs 50% (1/2)"
            ]
        );
    }

    #[test]
    fn sorts_by_percentage_with_missing_data_last() {
        let suite = suite(vec![
            file("/p/a.rs", (2, 2), (0, 2)),
            file("/p/b.rs", (0, 2), (2, 2)),
            file("/p/c.rs", (0, 0), (0, 0)),
            file("/p/d.rs", (1, 2), (1, 2)),
        ]);
        let mut tree = coverage_tree(&suite, Path::new("/p"), false);
        let mut names = |key, ascending| {
            sort_tree(&mut tree, key, ascending);
            tree.iter()
                .map(|node| node.name.chars().next().unwrap())
                .collect::<String>()
        };
        assert_eq!(names(SortKey::Lines, true), "bdac");
        assert_eq!(names(SortKey::Lines, false), "adbc");
        assert_eq!(names(SortKey::Branches, true), "adbc");
        assert_eq!(names(SortKey::Name, false), "dcba");
    }

    #[test]
    fn lines_of_a_state_are_grouped() {
        let line = |line, hits, branches_covered, branches_total| LineCoverage {
            line,
            hits,
            branches_covered,
            branches_total,
        };
        let lines = [
            line(0, 1, 0, 0),
            line(1, 2, 2, 2),
            line(2, 1, 1, 2),
            line(4, 0, 0, 2),
            line(5, 0, 0, 0),
            line(7, 1, 0, 0),
        ];
        assert_eq!(line_ranges(&lines, LineState::Covered), [(0, 1), (7, 7)]);
        assert_eq!(line_ranges(&lines, LineState::Partial), [(2, 2)]);
        assert_eq!(line_ranges(&lines, LineState::Uncovered), [(4, 5)]);
    }
}

//! Profiles as the views need them: flame graph layout, search, callers and formatting.

use crate::Profile;
use collections::{HashMap, HashSet};

const MILLISECONDS_PER_SECOND: f64 = 1000.;

/// `12.3 ms`, `1.20 s`.
pub(crate) fn format_weight(milliseconds: f64) -> String {
    if milliseconds >= 10. * MILLISECONDS_PER_SECOND {
        format!("{:.1} s", milliseconds / MILLISECONDS_PER_SECOND)
    } else if milliseconds >= MILLISECONDS_PER_SECOND {
        format!("{:.2} s", milliseconds / MILLISECONDS_PER_SECOND)
    } else if milliseconds >= 100. {
        format!("{milliseconds:.0} ms")
    } else {
        format!("{milliseconds:.1} ms")
    }
}

pub(crate) fn share(value: f64, total: f64) -> String {
    if total <= 0. {
        return "0%".to_string();
    }
    let percent = value / total * 100.;
    if percent >= 10. {
        format!("{percent:.0}%")
    } else {
        format!("{percent:.1}%")
    }
}

/// `12` or, when some calls were recursive, `12/1` (total/primitive), as `pstats` prints it.
pub(crate) fn format_calls(calls: f64, primitive: Option<f64>) -> String {
    match primitive {
        Some(primitive) if primitive != calls => format!("{calls:.0}/{primitive:.0}"),
        _ => format!("{calls:.0}"),
    }
}

pub(crate) fn frame_name(profile: &Profile, frame: u32) -> &str {
    profile
        .frames
        .get(frame as usize)
        .map_or("", |frame| frame.name.as_str())
}

/// Short file location of a frame: `index.js:12`.
pub(crate) fn frame_location(profile: &Profile, frame: u32) -> Option<String> {
    let frame = profile.frames.get(frame as usize)?;
    let name = frame.file.as_ref()?.file_name()?.to_string_lossy();
    Some(match frame.line {
        Some(line) => format!("{name}:{}", line.saturating_add(1)),
        None => name.into_owned(),
    })
}

/// One rectangle of the flame graph, in fractions of the zoomed width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FlameRect {
    pub node: u32,
    pub x: f32,
    pub width: f32,
}

/// Parent of every node; the root has none.
fn parents(profile: &Profile) -> Vec<Option<u32>> {
    let mut parents = vec![None; profile.nodes.len()];
    for (index, node) in profile.nodes.iter().enumerate() {
        for child in &node.children {
            if let Some(parent) = parents.get_mut(*child as usize) {
                *parent = Some(index as u32);
            }
        }
    }
    parents
}

/// The rows of the flame graph for the subtree under `focus`, the root first, without
/// rectangles narrower than `minimum_width`, so a row never has more than `1 / minimum_width`.
/// The callers of the focused node take the whole width.
pub(crate) fn flame_rows(profile: &Profile, focus: u32, minimum_width: f64) -> Vec<Vec<FlameRect>> {
    let parents = parents(profile);
    let mut rows = Vec::new();
    let mut ancestor = parents.get(focus as usize).copied().flatten();
    while let Some(node) = ancestor {
        rows.push(vec![FlameRect {
            node,
            x: 0.,
            width: 1.,
        }]);
        ancestor = parents.get(node as usize).copied().flatten();
    }
    rows.reverse();
    let total = profile
        .nodes
        .get(focus as usize)
        .map_or(0., |node| node.total);
    if total <= 0. {
        return rows;
    }
    let mut row = vec![(focus, 0f64)];
    while !row.is_empty() {
        let mut rects = Vec::new();
        let mut next = Vec::new();
        for (index, x) in row {
            let Some(node) = profile.nodes.get(index as usize) else {
                continue;
            };
            let width = node.total / total;
            if width < minimum_width {
                continue;
            }
            rects.push(FlameRect {
                node: index,
                x: x as f32,
                width: width as f32,
            });
            let mut child_x = x;
            for child in &node.children {
                next.push((*child, child_x));
                child_x += profile
                    .nodes
                    .get(*child as usize)
                    .map_or(0., |child| child.total / total);
            }
        }
        if !rects.is_empty() {
            rows.push(rects);
        }
        row = next;
    }
    rows
}

/// Frames whose name contains `query` in any case, or `None` when not searching.
pub(crate) fn matching_frames(profile: &Profile, query: &str) -> Option<HashSet<u32>> {
    let query = query.trim().to_lowercase();
    (!query.is_empty()).then(|| {
        profile
            .frames
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.name.to_lowercase().contains(&query))
            .map(|(index, _)| index as u32)
            .collect()
    })
}

/// Colour slot of a frame name, the same in every profile.
pub(crate) fn color_slot(name: &str, slots: u32) -> u32 {
    name.bytes()
        .fold(0u32, |hash, byte| {
            hash.wrapping_mul(31).wrapping_add(u32::from(byte))
        })
        .checked_rem(slots)
        .unwrap_or_default()
}

/// `start` and its heaviest descendants, at most 30 deep.
pub(crate) fn hottest_path(profile: &Profile, start: Option<u32>) -> Vec<u32> {
    std::iter::successors(start, |node| {
        profile
            .nodes
            .get(*node as usize)
            .and_then(|node| node.children.first().copied())
    })
    .take(30)
    .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MethodSort {
    Name,
    OwnTime,
    Total,
    Calls,
}

/// Indices into `profile.methods` that match `query`, in the order of `sort`.
pub(crate) fn method_rows(profile: &Profile, query: &str, sort: MethodSort) -> Vec<usize> {
    let matches = matching_frames(profile, query);
    let mut rows = profile
        .methods
        .iter()
        .enumerate()
        .filter(|(_, method)| {
            matches
                .as_ref()
                .is_none_or(|matches| matches.contains(&method.frame))
        })
        .collect::<Vec<_>>();
    match sort {
        // The profile lists its methods this way.
        MethodSort::OwnTime => {}
        MethodSort::Name => {
            rows.sort_by_cached_key(|(_, method)| frame_name(profile, method.frame).to_lowercase())
        }
        MethodSort::Total => rows.sort_by(|a, b| b.1.total.total_cmp(&a.1.total)),
        MethodSort::Calls => rows.sort_by(|a, b| {
            b.1.calls
                .unwrap_or_default()
                .total_cmp(&a.1.calls.unwrap_or_default())
        }),
    }
    rows.into_iter().map(|(index, _)| index).collect()
}

/// A caller or callee of a function, with what the calls between the two took.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CallSite {
    pub frame: u32,
    pub total: f64,
    /// `(calls, primitive calls)`, known for call-graph profiles (cProfile) only.
    pub calls: Option<(f64, f64)>,
}

/// Callers and callees of `frame`, heaviest first: the exact edges of a call-graph profile,
/// else summed from the call tree, counting a recursive function at its outermost call only.
pub(crate) fn call_sites(profile: &Profile, frame: u32) -> (Vec<CallSite>, Vec<CallSite>) {
    let sorted = |mut sites: Vec<CallSite>| {
        sites.sort_by(|a, b| b.total.total_cmp(&a.total).then(a.frame.cmp(&b.frame)));
        sites
    };
    if !profile.calls.is_empty() {
        let site = |other, edge: &crate::CallEdge| CallSite {
            frame: other,
            total: edge.total,
            calls: Some((edge.calls, edge.primitive_calls)),
        };
        let edges = profile.calls.iter();
        let callers = edges
            .clone()
            .filter(|edge| edge.callee == frame)
            .map(|edge| site(edge.caller, edge));
        let callees = edges
            .filter(|edge| edge.caller == frame)
            .map(|edge| site(edge.callee, edge));
        return (sorted(callers.collect()), sorted(callees.collect()));
    }
    enum Step {
        Enter { node: u32, parent: Option<u32> },
        Exit,
    }
    let mut callers: HashMap<u32, f64> = HashMap::default();
    let mut callees: HashMap<u32, f64> = HashMap::default();
    // How many calls of `frame` are above the node being visited.
    let mut above = 0usize;
    let mut stack = vec![Step::Enter {
        node: 0,
        parent: None,
    }];
    while let Some(step) = stack.pop() {
        let (index, parent) = match step {
            Step::Exit => {
                above = above.saturating_sub(1);
                continue;
            }
            Step::Enter { node, parent } => (node, parent),
        };
        let Some(node) = profile.nodes.get(index as usize) else {
            continue;
        };
        let parent_frame = parent
            .and_then(|parent| profile.nodes.get(parent as usize))
            .map(|parent| parent.frame);
        if let Some(parent_frame) = parent_frame {
            // The synthetic root calls nothing.
            if node.frame == frame && above == 0 && parent != Some(0) {
                *callers.entry(parent_frame).or_default() += node.total;
            }
            if parent_frame == frame && above == 1 {
                *callees.entry(node.frame).or_default() += node.total;
            }
        }
        if node.frame == frame {
            above += 1;
            stack.push(Step::Exit);
        }
        stack.extend(node.children.iter().map(|child| Step::Enter {
            node: *child,
            parent: Some(index),
        }));
    }
    let sites = |weights: HashMap<u32, f64>| {
        sorted(
            weights
                .into_iter()
                .map(|(frame, total)| CallSite {
                    frame,
                    total,
                    calls: None,
                })
                .collect(),
        )
    };
    (sites(callers), sites(callees))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tree::{FrameKey, TreeBuilder};

    /// main → work (6 ms, 1 of its own) → fib (3) → fib (2); main → idle (4).
    pub(crate) fn sample() -> Profile {
        let mut builder = TreeBuilder::new();
        for (stack, weight) in [
            (vec!["main", "work"], 1.),
            (vec!["main", "work", "fib"], 3.),
            (vec!["main", "work", "fib", "fib"], 2.),
            (vec!["main", "idle"], 4.),
        ] {
            builder.add_stack(stack.into_iter().map(FrameKey::named), weight);
        }
        builder.finish("node --cpu-prof", "ms")
    }

    fn outline(profile: &Profile, focus: u32, minimum: f64) -> Vec<String> {
        flame_rows(profile, focus, minimum)
            .iter()
            .map(|row| {
                row.iter()
                    .map(|rect| {
                        let frame = profile.nodes[rect.node as usize].frame;
                        let name = frame_name(profile, frame);
                        format!("{name}@{:.1}+{:.1}", rect.x, rect.width)
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    pub(crate) fn node(profile: &Profile, name: &str) -> u32 {
        profile
            .nodes
            .iter()
            .position(|node| frame_name(profile, node.frame) == name)
            .unwrap() as u32
    }

    #[test]
    fn weights_and_shares_are_short() {
        assert_eq!(format_weight(12.34), "12.3 ms");
        assert_eq!(format_weight(340.4), "340 ms");
        assert_eq!(format_weight(1234.), "1.23 s");
        assert_eq!(format_weight(12_340.), "12.3 s");
        assert_eq!(share(1., 8.), "12%");
        assert_eq!(share(1., 80.), "1.2%");
        assert_eq!(share(1., 0.), "0%");
        assert_eq!(format_calls(12., Some(1.)), "12/1");
        assert_eq!(format_calls(12., Some(12.)), "12");
    }

    #[test]
    fn flame_rows_zoom_and_drop_narrow_frames() {
        let profile = sample();
        assert_eq!(
            outline(&profile, 0, 0.002),
            [
                "all@0.0+1.0",
                "main@0.0+1.0",
                "work@0.0+0.6 idle@0.6+0.4",
                "fib@0.0+0.5",
                "fib@0.0+0.2",
            ]
        );
        assert_eq!(
            outline(&profile, node(&profile, "work"), 0.5),
            ["all@0.0+1.0", "main@0.0+1.0", "work@0.0+1.0", "fib@0.0+0.8"]
        );
    }

    #[test]
    fn an_empty_profile_has_only_its_ancestors() {
        let profile = TreeBuilder::new().finish("node", "ms");
        assert!(flame_rows(&profile, 0, 0.002).is_empty());
    }

    #[test]
    fn methods_are_filtered_and_sorted() {
        let profile = sample();
        let names = |query, sort| {
            method_rows(&profile, query, sort)
                .into_iter()
                .map(|index| frame_name(&profile, profile.methods[index].frame).to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("FI", MethodSort::OwnTime), ["fib"]);
        assert_eq!(names("", MethodSort::OwnTime)[0], "fib");
        assert_eq!(names("", MethodSort::Total)[..2], ["main", "work"]);
        assert_eq!(names("", MethodSort::Name)[..2], ["fib", "idle"]);
        assert_eq!(matching_frames(&profile, "  "), None);
    }

    #[test]
    fn callers_and_callees_count_recursion_once() {
        let profile = sample();
        let frame = |name| profile.nodes[node(&profile, name) as usize].frame;
        let (callers, callees) = call_sites(&profile, frame("fib"));
        let pairs = |sites: Vec<CallSite>| {
            sites
                .into_iter()
                .map(|site| (frame_name(&profile, site.frame).to_string(), site.total))
                .collect::<Vec<_>>()
        };
        assert_eq!(pairs(callers), [("work".to_string(), 5.)]);
        assert_eq!(pairs(callees), [("fib".to_string(), 2.)]);
        assert!(call_sites(&profile, frame("main")).0.is_empty());
    }

    #[test]
    fn the_hottest_path_follows_the_heaviest_child() {
        let profile = sample();
        let names = hottest_path(&profile, Some(0))
            .into_iter()
            .map(|node| frame_name(&profile, profile.nodes[node as usize].frame).to_string())
            .collect::<Vec<_>>();
        assert_eq!(names, ["all", "main", "work", "fib", "fib"]);
    }
}

//! V8 `.cpuprofile` JSON.

use crate::tree::{FrameKey, TreeBuilder};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn url_path(url: &str) -> Option<PathBuf> {
    if let Some(rest) = url.strip_prefix("file://") {
        let decoded = percent_decode(rest);
        // `file:///C:/x` on Windows.
        let trimmed = if decoded.len() > 2 && decoded.as_bytes()[2] == b':' {
            &decoded[1..]
        } else {
            &decoded[..]
        };
        return Some(PathBuf::from(trimmed));
    }
    let p = Path::new(url);
    p.is_absolute().then(|| p.to_path_buf())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a V8 CPU profile has frames from `root` outside `node_modules`.
pub(crate) fn cpuprofile_runs_code_of(json: &str, root: &Path) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(json) else {
        return false;
    };
    // Node reports real paths (`/private/tmp` for `/tmp` on macOS).
    let real = std::fs::canonicalize(root).ok();
    let roots: Vec<&Path> = std::iter::once(root).chain(real.as_deref()).collect();
    v.get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|n| {
            let url = n
                .pointer("/callFrame/url")
                .and_then(Value::as_str)
                .unwrap_or_default();
            url_path(url).is_some_and(|p| {
                roots.iter().any(|r| {
                    p.strip_prefix(r)
                        .is_ok_and(|rel| !rel.components().any(|c| c.as_os_str() == "node_modules"))
                })
            })
        })
}

/// The file on disk of one `$vscode.locations` entry and its 0-based line. The entry lists a
/// frame's places in order: the source it was mapped to, then the script that ran, which a
/// page serves from a URL and has no file.
fn source_location(entry: &Value) -> Option<(PathBuf, u32)> {
    entry.get("locations")?.as_array()?.iter().find_map(|l| {
        let path = Path::new(l.pointer("/source/path")?.as_str()?);
        let line = l.get("lineNumber")?.as_u64()?;
        path.is_absolute()
            .then(|| (path.to_path_buf(), line.saturating_sub(1) as u32))
    })
}

/// Adds a V8 CPU profile (`node --cpu-prof`), weighted by sampled time in milliseconds.
pub(crate) fn add_cpuprofile(b: &mut TreeBuilder, json: &str) -> Result<(), String> {
    let v: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let nodes = v.get("nodes").and_then(Value::as_array).ok_or("no nodes")?;
    let mut by_id: HashMap<i64, &Value> = HashMap::new();
    let mut parent: HashMap<i64, i64> = HashMap::new();
    for n in nodes {
        let Some(id) = n.get("id").and_then(Value::as_i64) else {
            continue;
        };
        by_id.insert(id, n);
        for c in n
            .get("children")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(c) = c.as_i64() {
                parent.insert(c, id);
            }
        }
    }
    // Self time per node: sample time deltas (µs); fall back to hit counts.
    let mut self_time: HashMap<i64, f64> = HashMap::new();
    let samples = v.get("samples").and_then(Value::as_array);
    let deltas = v.get("timeDeltas").and_then(Value::as_array);
    match (samples, deltas) {
        (Some(s), Some(d)) if s.len() == d.len() && !s.is_empty() => {
            // `timeDeltas[i]` is the time before sample `i`; it belongs to the previous sample.
            for (i, sample) in s.iter().enumerate() {
                let Some(id) = sample.as_i64() else { continue };
                let dt = d.get(i + 1).and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
                *self_time.entry(id).or_default() += dt / 1000.0;
            }
        }
        _ => {
            for (id, n) in &by_id {
                let hits = n.get("hitCount").and_then(Value::as_f64).unwrap_or(0.0);
                if hits > 0.0 {
                    self_time.insert(*id, hits);
                }
            }
        }
    }
    // A recording made through a debugger (js-debug) says where each frame is in the sources.
    let mapped = v.pointer("/$vscode/locations").and_then(Value::as_array);
    let frame_of = |n: &Value| -> Option<FrameKey> {
        let cf = n.get("callFrame")?;
        let name = cf
            .get("functionName")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let url = cf.get("url").and_then(Value::as_str).unwrap_or_default();
        if name == "(root)" {
            return None;
        }
        let name = if name.is_empty() {
            "(anonymous)".to_owned()
        } else {
            name.to_owned()
        };
        let (file, line) = n
            .get("locationId")
            .and_then(Value::as_u64)
            .and_then(|id| mapped?.get(id as usize))
            .and_then(source_location)
            .map(|(file, line)| (Some(file), Some(line)))
            .unwrap_or_else(|| {
                let file = url_path(url);
                let line = file
                    .as_ref()
                    .and(cf.get("lineNumber").and_then(Value::as_i64))
                    .filter(|l| *l >= 0)
                    .map(|l| l as u32);
                (file, line)
            });
        Some(FrameKey { name, file, line })
    };
    for (id, weight) in self_time {
        if weight <= 0.0 {
            continue;
        }
        let mut chain = Vec::new();
        let mut cur = Some(id);
        let mut guard = 0;
        while let Some(c) = cur {
            if let Some(f) = by_id.get(&c).and_then(|n| frame_of(n)) {
                chain.push(f);
            }
            cur = parent.get(&c).copied();
            guard += 1;
            if guard > 10_000 {
                break;
            }
        }
        chain.reverse();
        b.add_stack(chain, weight);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpuprofile_project_code_detection() {
        let profile = |url: &str| {
            format!(
                r#"{{"nodes":[{{"id":1,"callFrame":{{"functionName":"f","url":"{url}","lineNumber":0}}}}]}}"#
            )
        };
        let root = Path::new("/work/app");
        assert!(cpuprofile_runs_code_of(
            &profile("file:///work/app/src/index.ts"),
            root
        ));
        assert!(!cpuprofile_runs_code_of(
            &profile("file:///work/app/node_modules/pnpm/dist/pnpm.cjs"),
            root
        ));
        assert!(!cpuprofile_runs_code_of(
            &profile("file:///home/u/.cache/node/corepack/pnpm/lib/main.js"),
            root
        ));
        assert!(!cpuprofile_runs_code_of(
            &profile("node:internal/main"),
            root
        ));
    }

    #[test]
    fn cpuprofile_weights_by_time() {
        let json = r#"{"nodes":[
            {"id":1,"callFrame":{"functionName":"(root)","url":"","lineNumber":-1},"children":[2]},
            {"id":2,"callFrame":{"functionName":"main","url":"file:///app/my%20dir/index.js","lineNumber":3},"children":[3,4]},
            {"id":3,"callFrame":{"functionName":"","url":"file:///app/my%20dir/index.js","lineNumber":7}},
            {"id":4,"callFrame":{"functionName":"(garbage collector)","url":"","lineNumber":-1}}],
            "startTime":0,"endTime":10,"samples":[3,3,2,4],"timeDeltas":[0,1000,2000,500]}"#;
        let mut b = TreeBuilder::new();
        add_cpuprofile(&mut b, json).unwrap();
        let p = b.finish("node", "ms");
        // Sample i gets delta i+1: 3→1ms, 3→2ms, 2→0.5ms, 4→0.
        assert!((p.total - 3.5).abs() < 1e-9);
        let main = p.frames.iter().find(|f| f.name == "main").unwrap();
        assert_eq!(
            main.file.as_deref(),
            Some(Path::new("/app/my dir/index.js"))
        );
        assert_eq!(main.line, Some(3));
        assert!(p.frames.iter().any(|f| f.name == "(anonymous)"));
        assert!(add_cpuprofile(&mut TreeBuilder::new(), "{}").is_err());
    }

    #[test]
    fn cpuprofile_frames_take_the_source_a_debugger_mapped_them_to() {
        // js-debug's recording of a page: scripts are URLs, and `$vscode.locations` holds where
        // each frame is in the sources (1-based lines), first the mapped file, then the script.
        let json = r#"{"nodes":[
            {"id":1,"callFrame":{"functionName":"(root)","url":"","lineNumber":-1},"children":[2,3,4]},
            {"id":2,"callFrame":{"functionName":"increment","url":"http://localhost:5173/src/App.vue","lineNumber":40},"hitCount":3,"locationId":0},
            {"id":3,"callFrame":{"functionName":"inline","url":"http://localhost:5173/","lineNumber":9},"hitCount":1,"locationId":1},
            {"id":4,"callFrame":{"functionName":"(idle)","url":"","lineNumber":-1},"hitCount":1,"locationId":2}],
            "$vscode":{"rootPath":"/work/shop","locations":[
              {"locations":[
                {"lineNumber":13,"columnNumber":10,"source":{"path":"/work/shop/src/App.vue","sourceReference":0}},
                {"lineNumber":41,"columnNumber":21,"source":{"path":"localhost꞉5173/src/App.vue","sourceReference":7}}]},
              {"locations":[{"lineNumber":10,"columnNumber":1,"source":{"path":"localhost꞉5173/","sourceReference":9}}]},
              {"locations":[]}]}}"#;
        let app = if cfg!(windows) {
            r"C:\work\shop\src\App.vue"
        } else {
            "/work/shop/src/App.vue"
        };
        let json = json.replace(
            "\"/work/shop/src/App.vue\"",
            &serde_json::to_string(app).unwrap(),
        );
        let mut b = TreeBuilder::new();
        add_cpuprofile(&mut b, &json).unwrap();
        let p = b.finish("node", "samples");
        let frame = |name: &str| p.frames.iter().find(|f| f.name == name).unwrap();
        assert_eq!(frame("increment").file.as_deref(), Some(Path::new(app)));
        assert_eq!(frame("increment").line, Some(12));
        // No file on disk behind the frame: it stays without one.
        assert_eq!(
            (frame("inline").file.as_deref(), frame("inline").line),
            (None, None)
        );
        assert_eq!(frame("(idle)").file, None);
    }

    #[test]
    fn cpuprofile_without_deltas_uses_hit_counts() {
        let json = r#"{"nodes":[{"id":1,"callFrame":{"functionName":"(root)","url":""},"children":[2]},
            {"id":2,"callFrame":{"functionName":"f","url":"node:internal/x"},"hitCount":4}]}"#;
        let mut b = TreeBuilder::new();
        add_cpuprofile(&mut b, json).unwrap();
        let p = b.finish("node", "samples");
        assert_eq!(p.total, 4.0);
        assert_eq!(p.frames.iter().find(|f| f.name == "f").unwrap().file, None);
    }
}

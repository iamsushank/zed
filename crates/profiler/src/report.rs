//! The model of a profile, and reading one from what a run left behind or from a saved file.

use crate::tree::TreeBuilder;
use crate::{cpuprofile, pstats};
use anyhow::{Context as _, Result, anyhow, bail};
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// The largest profile that is read, as all of it is held in memory.
const MAX_FILE_SIZE: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileFrame {
    pub name: String,
    pub file: Option<PathBuf>,
    /// 0-based.
    pub line: Option<u32>,
}

/// A call-tree node; node 0 is the synthetic root (`all`).
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileNode {
    /// Index into [`Profile::frames`].
    pub frame: u32,
    /// Weight of this node and everything it called.
    pub total: f64,
    /// Weight sampled in this node itself.
    pub self_weight: f64,
    /// Indices into [`Profile::nodes`], heaviest first.
    pub children: Vec<u32>,
}

/// Per-function totals (a recursive function's samples count once in `total`).
#[derive(Clone, Debug, PartialEq)]
pub struct MethodStat {
    pub frame: u32,
    pub self_weight: f64,
    pub total: f64,
    /// Calls, when the profiler counts them (cProfile); sampling profilers don't.
    pub calls: Option<f64>,
    /// Calls that were not recursive (`pstats`' primitive calls).
    pub primitive_calls: Option<f64>,
}

/// What one function spent when called from another, as a call-graph profiler (cProfile)
/// records it. Sampling profilers leave [`Profile::calls`] empty; their callers and callees
/// come from the call tree.
#[derive(Clone, Debug, PartialEq)]
pub struct CallEdge {
    /// Index into [`Profile::frames`].
    pub caller: u32,
    pub callee: u32,
    /// Weight spent in the callee itself on these calls.
    pub self_weight: f64,
    /// Weight of these calls, including what the callee called.
    pub total: f64,
    pub calls: f64,
    pub primitive_calls: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    /// `node --cpu-prof`, `V8 CPU profile` or `cProfile`.
    pub profiler: String,
    /// `ms` (time-weighted).
    pub unit: String,
    pub total: f64,
    pub frames: Vec<ProfileFrame>,
    /// Depth-first; `nodes[0]` is the root.
    pub nodes: Vec<ProfileNode>,
    /// Sorted by self weight, heaviest first.
    pub methods: Vec<MethodStat>,
    /// Exact caller → callee totals of a call-graph profile; its call tree is then rebuilt
    /// from them, so below the first level it is an estimate. Empty for sampled profiles.
    pub calls: Vec<CallEdge>,
}

/// Where a prepared run's profile will be, and how to read it.
#[derive(Clone, Debug, PartialEq)]
pub enum ProfileSpec {
    /// Every `*.cpuprofile` in `dir` (one per Node.js process). Processes that
    /// ran no code of `root` (the package manager of an npm script) are left
    /// out when another one did.
    CpuProfiles { dir: PathBuf, root: PathBuf },
    /// A snapshot file the user opened: a V8 `.cpuprofile` (`node --cpu-prof`, Chrome
    /// DevTools, CI) or a `pstats` file (cProfile, profile), told apart by content.
    /// Relative source files of a `pstats` file resolve against `root`, then its directory.
    SnapshotFile {
        path: PathBuf,
        root: Option<PathBuf>,
    },
    /// What `python_profile.py` wrote in `dir`: `profile.pstats`. Relative source files
    /// resolve against `root`.
    PythonRun { dir: PathBuf, root: PathBuf },
}

fn files_with_ext(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == ext))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_SIZE {
        bail!("it is larger than {} MB", MAX_FILE_SIZE / (1024 * 1024));
    }
    Ok(bytes)
}

fn nothing_recorded(what: &str) -> anyhow::Error {
    anyhow!("The run produced no profile ({what}).")
}

/// Reads the profile described by `spec`. Blocking: call from a background thread.
pub fn collect(spec: &ProfileSpec) -> Result<Profile> {
    let mut b = TreeBuilder::new();
    match spec {
        ProfileSpec::CpuProfiles { dir, root } => {
            let mut texts = Vec::new();
            for f in files_with_ext(dir, "cpuprofile") {
                let bytes = read_bounded(&f)
                    .with_context(|| format!("Cannot read the profile {}", f.display()))?;
                texts.push((String::from_utf8_lossy(&bytes).into_owned(), f));
            }
            if texts
                .iter()
                .any(|(t, _)| cpuprofile::cpuprofile_runs_code_of(t, root))
            {
                texts.retain(|(t, _)| cpuprofile::cpuprofile_runs_code_of(t, root));
            }
            for (text, f) in texts {
                if let Err(e) = cpuprofile::add_cpuprofile(&mut b, &text) {
                    log::warn!("{}: {e}", f.display());
                }
            }
            if b.is_empty() {
                return Err(nothing_recorded("no .cpuprofile was written"));
            }
            Ok(b.finish("node --cpu-prof", "ms"))
        }
        ProfileSpec::SnapshotFile { path, root } => {
            let name = path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            let bytes = read_bounded(path).map_err(|e| anyhow!("Cannot read {name}: {e}"))?;
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            // The content decides (`node --cpu-prof-name=cpu.prof` writes JSON); the extension only
            // names what a file that is neither failed to be.
            let json = bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{');
            if pstats::looks_like_pstats(&bytes)
                || (!json && matches!(ext.as_str(), "pstats" | "pstat" | "prof"))
            {
                let bases: Vec<&Path> = root
                    .iter()
                    .map(PathBuf::as_path)
                    .chain(path.parent())
                    .collect();
                let profile = pstats::read(&bytes, &bases, "cProfile")
                    .map_err(|e| anyhow!("{name} is not a cProfile snapshot ({e})."))?;
                if profile.methods.is_empty() {
                    bail!("{name} has no calls.");
                }
                return Ok(profile);
            }
            let text = String::from_utf8_lossy(&bytes);
            cpuprofile::add_cpuprofile(&mut b, &text)
                .map_err(|e| anyhow!("{name} is not a V8 CPU profile ({e})."))?;
            if b.is_empty() {
                bail!("{name} has no samples.");
            }
            let mut profile = b.finish("V8 CPU profile", "ms");
            // A profile recorded on another machine (CI) names files that aren't here.
            for f in &mut profile.frames {
                if f.file.as_ref().is_some_and(|p| !p.is_file()) {
                    (f.file, f.line) = (None, None);
                }
            }
            Ok(profile)
        }
        ProfileSpec::PythonRun { dir, root } => {
            let file = dir.join("profile.pstats");
            // A run that was killed or left through `os._exit`.
            if !file.exists() {
                return Err(nothing_recorded("cProfile wrote no profile"));
            }
            let bytes = read_bounded(&file)
                .map_err(|e| anyhow!("Cannot read the cProfile profile: {e}"))?;
            let profile = pstats::read(&bytes, &[root, dir], "cProfile")
                .map_err(|e| anyhow!("Cannot read the cProfile profile: {e}"))?;
            if profile.methods.is_empty() {
                return Err(nothing_recorded("cProfile recorded no calls"));
            }
            Ok(profile)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_opened_file_that_is_no_cpuprofile_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        for (file, text, says) in [
            ("notes.cpuprofile", "hello", "is not a V8 CPU profile"),
            (
                "other.cpuprofile",
                r#"{"a":1}"#,
                "is not a V8 CPU profile (no nodes)",
            ),
            (
                "empty.cpuprofile",
                r#"{"nodes":[],"samples":[],"timeDeltas":[]}"#,
                "has no samples",
            ),
        ] {
            let path = dir.path().join(file);
            std::fs::write(&path, text).unwrap();
            let err = collect(&ProfileSpec::SnapshotFile { path, root: None })
                .unwrap_err()
                .to_string();
            assert_eq!(err.split_once(' ').unwrap().0, file);
            assert!(err.contains(says), "{}", err);
        }
        let missing = collect(&ProfileSpec::SnapshotFile {
            path: dir.path().join("gone.cpuprofile"),
            root: None,
        });
        assert!(
            missing
                .unwrap_err()
                .to_string()
                .starts_with("Cannot read gone.cpuprofile")
        );
    }

    #[test]
    fn an_opened_pstats_file_is_told_apart_by_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.out");
        std::fs::write(&path, include_bytes!("../testdata/fib.prof")).unwrap();
        std::fs::write(dir.path().join("work.py"), "").unwrap();
        let p = collect(&ProfileSpec::SnapshotFile { path, root: None }).unwrap();
        assert_eq!((p.profiler.as_str(), p.unit.as_str()), ("cProfile", "ms"));
        assert!(!p.calls.is_empty());
        let fib = p.frames.iter().find(|f| f.name == "fib").unwrap();
        assert_eq!(
            fib.file.as_deref(),
            Some(dir.path().join("work.py").as_path()),
            "relative to the snapshot"
        );

        // A Go pprof profile (gzip) named `.prof`.
        let bad = dir.path().join("bad.prof");
        std::fs::write(&bad, b"\x1f\x8b\x08\x00").unwrap();
        let err = collect(&ProfileSpec::SnapshotFile {
            path: bad,
            root: None,
        })
        .unwrap_err()
        .to_string();
        assert!(
            err.starts_with("bad.prof is not a cProfile snapshot"),
            "{}",
            err
        );

        // `node --cpu-prof --cpu-prof-name=cpu.prof`.
        let v8 = dir.path().join("cpu.prof");
        let json = r#"{"nodes":[{"id":1,"callFrame":{"functionName":"(root)","url":"","lineNumber":-1},"children":[2]},
            {"id":2,"callFrame":{"functionName":"work","url":"","lineNumber":0}}],"samples":[2,2],"timeDeltas":[0,1000]}"#;
        std::fs::write(&v8, json).unwrap();
        let p = collect(&ProfileSpec::SnapshotFile {
            path: v8,
            root: None,
        })
        .unwrap();
        assert_eq!(p.profiler, "V8 CPU profile");
    }
}

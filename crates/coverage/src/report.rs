//! The coverage data of a run, and reading the report a run left behind:
//!
//! | runtime | tool | report |
//! |---|---|---|
//! | Rust (`cargo test` / `run` / `nextest`) | `cargo llvm-cov` | lcov |
//! | JS / TS (Vitest, Jest) | the runner's `--coverage` | lcov |
//! | Python (pytest, scripts) | coverage.py (`coverage run`, then `coverage lcov`) | lcov |
//! | Go (`go test`) | `-coverprofile` | Go cover profile |
//!
//! JaCoCo, Cobertura and SimpleCov reports are read when the user imports them. Lines are
//! 0-based.

use crate::{goprofile, lcov};
use anyhow::{Context as _, Result, anyhow};
use collections::HashMap;
use run_tool::{RunConfig, wrap};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Coverage of one source line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineCoverage {
    /// 0-based.
    pub line: u32,
    /// Execution count (JaCoCo: covered instructions); 0 = not covered.
    pub hits: u32,
    pub branches_total: u32,
    pub branches_covered: u32,
}

impl LineCoverage {
    /// Covered, but not every branch (or block) on the line.
    pub fn partial(&self) -> bool {
        self.hits > 0 && self.branches_covered < self.branches_total
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileCoverage {
    pub path: PathBuf,
    /// Sorted by line.
    pub lines: Vec<LineCoverage>,
    pub lines_total: u32,
    pub lines_covered: u32,
    pub branches_total: u32,
    pub branches_covered: u32,
}

/// One coverage run's report.
#[derive(Clone, Debug, PartialEq)]
pub struct CoverageSuite {
    /// Tool that produced it, e.g. `cargo-llvm-cov`, `JaCoCo`.
    pub runner: String,
    /// Whether branch counts are meaningful (lcov `BRDA`, JaCoCo); Go profiles only have blocks.
    pub has_branches: bool,
    /// Sorted by path.
    pub files: Vec<FileCoverage>,
}

/// Where the report of a prepared run will be, and how to read it.
#[derive(Clone, Debug, PartialEq)]
pub enum CoverageReportSpec {
    /// An lcov tracefile; relative `SF:` paths resolve against `base`.
    Lcov {
        runner: String,
        path: PathBuf,
        base: PathBuf,
    },
    /// `go test -coverprofile`; import paths under `module` map to `module_dir`.
    GoProfile {
        path: PathBuf,
        module: String,
        module_dir: PathBuf,
    },
    /// The tool's raw data is exported to lcov by `argv` first (coverage.py: `… -m coverage lcov -o <lcov>`).
    Exported {
        runner: String,
        argv: Vec<String>,
        cwd: PathBuf,
        env: HashMap<String, String>,
        lcov: PathBuf,
    },
}

// Charge a unit per line or branch across all reports in a run, including duplicates.
// Allow large multi-module projects while bounding the number of in-memory map entries.
pub(crate) const MAX_WORK: u64 = 4_000_000;
// Sources may live on another machine. Bound a single expansion even without the source:
// a 100k-line Go block or 65k-way generated switch still fits.
pub(crate) const MAX_BLOCK_LINES: u64 = 100_000;
pub(crate) const MAX_LINE_BRANCHES: u32 = 65_535;
/// Go blocks are keyed by their `start,end` text, kept once per covered line; real ones are ~20 bytes.
pub(crate) const MAX_RANGE_LEN: usize = 64;
const MAX_REPORT_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const TOO_LARGE: &str = "The coverage report is too large to read.";
pub(crate) const INCOMPLETE: &str = "The coverage report is incomplete or contains invalid counts.";
const PATH_BYTES_PER_UNIT: u64 = 16;

/// Line data merged from one or more report records.
pub(crate) struct Accumulator {
    pub(crate) files: BTreeMap<PathBuf, BTreeMap<u32, LineAcc>>,
    pub(crate) has_branches: bool,
    pub(crate) spent: u64,
    pub(crate) limit: u64,
}

impl Default for Accumulator {
    fn default() -> Self {
        Self {
            files: BTreeMap::new(),
            has_branches: false,
            spent: 0,
            limit: MAX_WORK,
        }
    }
}

#[derive(Default)]
pub(crate) struct LineAcc {
    pub(crate) hits: u64,
    /// Branch (or block) key → taken.
    pub(crate) branches: BTreeMap<String, bool>,
}

impl Accumulator {
    pub(crate) fn charge(&mut self, n: u64) -> Result<()> {
        self.spent = self
            .spent
            .checked_add(n)
            .filter(|&total| total <= self.limit)
            .ok_or_else(|| anyhow!(TOO_LARGE))?;
        Ok(())
    }

    pub(crate) fn line(&mut self, file: &Path, line: u32, hits: u64) {
        let acc = self
            .files
            .entry(file.to_path_buf())
            .or_default()
            .entry(line)
            .or_default();
        acc.hits = acc.hits.saturating_add(hits);
    }

    /// A branch outcome on `line`; the same `key` from several records counts once (taken if any).
    pub(crate) fn branch(&mut self, file: &Path, line: u32, key: String, taken: bool) {
        let acc = self
            .files
            .entry(file.to_path_buf())
            .or_default()
            .entry(line)
            .or_default();
        let b = acc.branches.entry(key).or_default();
        *b |= taken;
    }

    /// Declares `file` (a report entry without line data still lists the file).
    pub(crate) fn file(&mut self, file: &Path) {
        self.files.entry(file.to_path_buf()).or_default();
    }

    /// `file` for untrusted readers: charged by path length too, since thousands of distinct long
    /// paths cost memory even with no line data.
    pub(crate) fn declare_file(&mut self, file: &Path) -> Result<()> {
        let bytes = file.as_os_str().len() as u64;
        // Every line lookup compares this path, and relocation walks its ancestors.
        if bytes > 4096 {
            return Err(anyhow!(TOO_LARGE));
        }
        self.charge(1 + bytes / PATH_BYTES_PER_UNIT)?;
        self.files.entry(file.to_path_buf()).or_default();
        Ok(())
    }

    pub(crate) fn finish(self, runner: &str) -> CoverageSuite {
        let files = self
            .files
            .into_iter()
            .map(|(path, lines)| {
                let lines: Vec<LineCoverage> = lines
                    .into_iter()
                    .map(|(line, acc)| LineCoverage {
                        line,
                        hits: u32::try_from(acc.hits).unwrap_or(u32::MAX),
                        branches_total: acc.branches.len() as u32,
                        branches_covered: acc.branches.values().filter(|t| **t).count() as u32,
                    })
                    .collect();
                FileCoverage {
                    path,
                    lines_total: lines.len() as u32,
                    lines_covered: lines.iter().filter(|l| l.hits > 0).count() as u32,
                    branches_total: lines.iter().map(|l| l.branches_total).sum(),
                    branches_covered: lines.iter().map(|l| l.branches_covered).sum(),
                    lines,
                }
            })
            .collect();
        CoverageSuite {
            runner: runner.to_owned(),
            has_branches: self.has_branches,
            files,
        }
    }
}

/// Reads the report described by `spec` (running coverage.py's lcov export first).
/// Blocking: call from a blocking thread.
pub fn collect(spec: &CoverageReportSpec) -> Result<CoverageSuite> {
    match spec {
        CoverageReportSpec::Lcov { runner, path, base } => {
            let text = read_report(path)?;
            Ok(lcov::parse(&text, base).finish(runner))
        }
        CoverageReportSpec::GoProfile {
            path,
            module,
            module_dir,
        } => {
            let text = read_report(path)?;
            Ok(goprofile::parse(&text, module, module_dir)
                .map_err(|e| anyhow!("{}: {}", path.display(), e))?
                .finish("go test -cover"))
        }
        CoverageReportSpec::Exported {
            runner,
            argv,
            cwd,
            env,
            lcov,
        } => {
            let text = export(argv, cwd, env)
                .and_then(|()| read_report(lcov))
                .context("exporting the coverage data failed")?;
            Ok(lcov::parse(&text, cwd).finish(runner))
        }
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "runs on a background thread, which may block"
)]
fn export(argv: &[String], cwd: &Path, env: &HashMap<String, String>) -> Result<()> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| anyhow!("empty coverage export command"))?;
    let config = RunConfig {
        name: String::new(),
        command: program.clone(),
        args: args.to_vec(),
        cwd: cwd.to_path_buf(),
        env: env.clone(),
    };
    let output = Command::new(wrap::resolve(program, &config))
        .current_dir(cwd)
        .envs(env)
        .args(args)
        .output()
        .with_context(|| format!("cannot run {program}"))?;
    if !output.status.success() {
        let text = if output.stderr.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        };
        return Err(anyhow!("{}", String::from_utf8_lossy(text).trim()));
    }
    Ok(())
}

/// quick-xml can reach EOF while elements are still open.
pub(crate) fn report_event<'a>(
    reader: &mut quick_xml::Reader<&'a [u8]>,
    depth: &mut usize,
) -> Result<quick_xml::events::Event<'a>> {
    use quick_xml::events::Event;
    let event = reader.read_event().map_err(|e| anyhow!(e.to_string()))?;
    match event {
        Event::Start(_) => *depth += 1,
        Event::End(_) => *depth = depth.checked_sub(1).ok_or_else(|| anyhow!(INCOMPLETE))?,
        Event::Eof if *depth != 0 => return Err(anyhow!(INCOMPLETE)),
        _ => {}
    }
    Ok(event)
}

/// Reads a whole report; one too big to hold in memory fails like an over-budget one.
pub(crate) fn read_bounded(path: &Path) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind, Read};
    let too_large = || {
        Error::new(
            ErrorKind::InvalidData,
            format!("{}: {TOO_LARGE}", path.display()),
        )
    };
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_REPORT_BYTES {
        return Err(too_large());
    }
    let mut text = String::with_capacity(len as usize + 1);
    file.take(MAX_REPORT_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_REPORT_BYTES {
        return Err(too_large());
    }
    Ok(text)
}

fn read_report(path: &Path) -> Result<String> {
    read_bounded(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            anyhow!("the run produced no coverage report ({})", path.display())
        }
        _ => e.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_rejects_excess_work_without_changing_data() {
        let mut acc = Accumulator {
            limit: 3,
            ..Default::default()
        };
        let f = Path::new("/p/a.rs");
        acc.charge(2).unwrap();
        acc.line(f, 0, 1);
        acc.branch(f, 0, "0:0".into(), true);
        acc.has_branches = true;

        assert!(acc.charge(2).is_err());
        assert_eq!(acc.spent, 2);
        assert!(acc.has_branches);
        let line = &acc.files[f][&0];
        assert_eq!(line.hits, 1);
        assert!(line.branches["0:0"]);
        acc.charge(1).unwrap();
        assert_eq!(acc.spent, 3);
    }

    #[test]
    fn charge_rejects_overflow() {
        let mut acc = Accumulator {
            limit: u64::MAX,
            ..Default::default()
        };
        acc.charge(u64::MAX).unwrap();
        assert!(acc.charge(1).is_err());
        assert_eq!(acc.spent, u64::MAX);
    }

    #[test]
    fn accumulator_merges_records_of_the_same_file() {
        let mut acc = Accumulator::default();
        let f = Path::new("/p/a.rs");
        acc.line(f, 0, 1);
        acc.line(f, 0, 2);
        acc.line(f, 3, 0);
        acc.branch(f, 0, "0:0".into(), true);
        acc.branch(f, 0, "0:1".into(), false);
        acc.branch(f, 0, "0:1".into(), false);
        acc.file(Path::new("/p/empty.rs"));
        let suite = acc.finish("t");
        assert_eq!(suite.files.len(), 2);
        let a = &suite.files[0];
        assert_eq!(a.path, f);
        assert_eq!(
            (
                a.lines_total,
                a.lines_covered,
                a.branches_total,
                a.branches_covered
            ),
            (2, 1, 2, 1)
        );
        assert_eq!(
            a.lines[0],
            LineCoverage {
                line: 0,
                hits: 3,
                branches_total: 2,
                branches_covered: 1
            }
        );
        assert!(a.lines[0].partial());
        assert!(!a.lines[1].partial());
        assert_eq!(suite.files[1].lines_total, 0);
    }
}

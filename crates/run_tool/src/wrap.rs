//! Helpers for running a configuration under another tool (coverage, profilers):
//! resolving its directory and tools, and taking its command line apart.

use crate::RunConfig;
use anyhow::Result;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use util::ResultExt as _;

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// File name of `command` without a Windows executable extension: `/usr/bin/python3` → `python3`.
pub fn program_name(command: &str) -> String {
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let lower = name.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat"] {
        if lower.ends_with(ext) {
            return name[..name.len() - ext.len()].to_owned();
        }
    }
    name.to_owned()
}

/// `python`, `python3`, `python3.12`, `py`.
pub fn is_python(command: &str) -> bool {
    let n = program_name(command);
    n == "py"
        || n.strip_prefix("python")
            .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// The search path the configuration runs with: its `PATH` override, which includes what the
/// project's environment (direnv, mise) sets, else the editor's own.
fn search_path(config: &RunConfig) -> Option<OsString> {
    config
        .env
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| OsString::from(value))
        .or_else(|| std::env::var_os("PATH"))
}

/// A program on the search path of the configuration.
pub fn find_executable(name: &str, config: &RunConfig) -> Option<PathBuf> {
    which::which_in(name, search_path(config), &config.cwd).ok()
}

/// `node_modules/.bin/<name>` in `dir` or an ancestor up to (and including) `root`.
pub fn node_bin(name: &str, dir: &Path, root: &Path) -> Option<PathBuf> {
    let names = if cfg!(windows) {
        vec![format!("{name}.cmd"), format!("{name}.exe")]
    } else {
        vec![name.to_owned()]
    };
    for d in dir.ancestors() {
        let bin = d.join("node_modules").join(".bin");
        if let Some(found) = names.iter().map(|n| bin.join(n)).find(|p| p.is_file()) {
            return Some(found);
        }
        if d == root {
            break;
        }
    }
    None
}

/// `node_modules/<package>` in `dir` or an ancestor up to `root`.
pub fn node_package(package: &str, dir: &Path, root: &Path) -> bool {
    node_package_json(package, dir, root).is_some()
}

/// The installed version of `node_modules/<package>` (see [`node_package`]).
pub fn node_package_version(package: &str, dir: &Path, root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(node_package_json(package, dir, root)?).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    json.get("version")?.as_str().map(str::to_owned)
}

fn node_package_json(package: &str, dir: &Path, root: &Path) -> Option<PathBuf> {
    for d in dir.ancestors() {
        let manifest = d.join("node_modules").join(package).join("package.json");
        if manifest.is_file() {
            return Some(manifest);
        }
        if d == root {
            break;
        }
    }
    None
}

/// A tool from the project (`node_modules/.bin`) or the search path.
pub fn find_tool(name: &str, config: &RunConfig, root: &Path) -> Option<PathBuf> {
    node_bin(name, &config.cwd, root).or_else(|| find_executable(name, config))
}

/// Whether `argv` runs and exits successfully (version probes); output is discarded. A probe
/// that takes longer than [`PROBE_TIMEOUT`] (a project manager syncing its environment) counts
/// as no. Blocking: call from a background thread.
#[allow(
    clippy::disallowed_methods,
    reason = "runs on a background thread, which may block"
)]
pub fn probe(argv: &[String], config: &RunConfig) -> bool {
    let Some((program, args)) = argv.split_first() else {
        return false;
    };
    let program = resolve(program, config);
    let mut command = Command::new(program);
    command
        .current_dir(&config.cwd)
        .envs(&config.env)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                child.kill().log_err();
                child.wait().log_err();
                return false;
            }
        }
    }
}

/// `program` as spawnable: bare names through the configuration's search path.
pub fn resolve(program: &str, config: &RunConfig) -> PathBuf {
    let p = Path::new(program);
    if p.components().count() == 1
        && let Some(found) = find_executable(program, config)
    {
        return found;
    }
    config.cwd.join(p)
}

/// A Python command line split into the interpreter part and what it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonCommand {
    /// Everything up to and including the interpreter (`uv run python`, `.venv/bin/python -X utf8`).
    pub interpreter: Vec<String>,
    /// `-m pytest …`, `script.py …`.
    pub target: Vec<String>,
    /// `uv` / `poetry` / `pipenv` when the interpreter runs through a project manager.
    pub manager: Option<String>,
}

/// Splits `python … script.py`, `python -m pytest …`, `.venv/bin/pytest …` and
/// `uv run pytest …` style command lines. `None` when no Python is involved.
pub fn python_command(config: &RunConfig) -> Option<PythonCommand> {
    let tokens: Vec<String> = std::iter::once(config.command.clone())
        .chain(config.args.iter().cloned())
        .collect();
    let manager = ["uv", "poetry", "pipenv", "pdm", "hatch", "rye"]
        .into_iter()
        .find(|m| program_name(&config.command) == *m)
        .map(str::to_owned);
    // Behind another program (`docker run python`, `make pytest`) the word is only its argument.
    let candidates = if manager.is_some() { tokens.len() } else { 1 };
    for (k, t) in tokens.iter().enumerate().take(candidates) {
        if is_python(t) {
            let mut interpreter = tokens[..=k].to_vec();
            let mut rest = &tokens[k + 1..];
            // Interpreter options stay with the interpreter (`-u`, `-X utf8`); `-m` and `-c`
            // start the target.
            while let Some(first) = rest.first() {
                if first == "-m" || first == "-c" || !first.starts_with('-') {
                    break;
                }
                let takes_value = matches!(first.as_str(), "-X" | "-W");
                let n = if takes_value { 2 } else { 1 }.min(rest.len());
                interpreter.extend(rest[..n].iter().cloned());
                rest = &rest[n..];
            }
            return Some(PythonCommand {
                interpreter,
                target: rest.to_vec(),
                manager,
            });
        }
        let name = program_name(t);
        if name == "pytest" || name == "py.test" {
            let target = std::iter::once("-m".to_owned())
                .chain(std::iter::once("pytest".to_owned()))
                .chain(tokens[k + 1..].iter().cloned())
                .collect();
            let interpreter = if k > 0 {
                tokens[..k]
                    .iter()
                    .cloned()
                    .chain(std::iter::once("python".to_owned()))
                    .collect()
            } else if t.contains(['/', '\\']) {
                vec![sibling_python(Path::new(t))]
            } else {
                vec![if cfg!(windows) { "python" } else { "python3" }.to_owned()]
            };
            return Some(PythonCommand {
                interpreter,
                target,
                manager,
            });
        }
    }
    manager_run_script(&tokens, manager)
}

/// `uv run [options] script.py …` / `uv run [options] -m module …` (#5874): the runner starts
/// Python without naming it, so the interpreter part is the runner's command plus `python`.
fn manager_run_script(tokens: &[String], manager: Option<String>) -> Option<PythonCommand> {
    if manager.is_none() || tokens.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    let k = (2..tokens.len()).find(|&k| {
        let t = tokens[k].as_str();
        let value = tokens[k - 1].starts_with("--")
            && !tokens[k - 1].contains('=')
            && takes_value(&tokens[k - 1]);
        !value && (t == "-m" || t == "--module" || (!t.starts_with('-') && t.ends_with(".py")))
    })?;
    let mut target = tokens[k..].to_vec();
    if target[0] == "--module" {
        target[0] = "-m".into();
    }
    let interpreter = tokens[..k]
        .iter()
        .cloned()
        .chain(std::iter::once("python".to_owned()))
        .collect();
    Some(PythonCommand {
        interpreter,
        target,
        manager,
    })
}

/// `uv run` / `poetry run` / `pdm run` options that take a separate value.
fn takes_value(option: &str) -> bool {
    matches!(
        option,
        "--with"
            | "--with-editable"
            | "--with-requirements"
            | "--project"
            | "--directory"
            | "--python"
            | "--package"
            | "--extra"
            | "--group"
            | "--env-file"
            | "--index"
            | "--index-url"
            | "--extra-index-url"
    )
}

/// The interpreter next to a virtualenv's `bin/pytest`.
fn sibling_python(tool: &Path) -> String {
    let dir = tool.parent().unwrap_or(Path::new(""));
    let candidates: &[&str] = if cfg!(windows) {
        &["python.exe"]
    } else {
        &["python", "python3"]
    };
    candidates
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.exists())
        .unwrap_or_else(|| dir.join(candidates[0]))
        .to_string_lossy()
        .into_owned()
}

/// The `package.json` script a `npm|pnpm|yarn|bun run <script>` configuration runs.
pub fn npm_script(config: &RunConfig) -> Option<(String, String)> {
    let pm = program_name(&config.command);
    if !matches!(pm.as_str(), "npm" | "pnpm" | "yarn" | "bun") {
        return None;
    }
    let mut args = config.args.iter();
    let first = args.next()?;
    let name = if first == "run" || first == "run-script" {
        args.next()?
    } else {
        first
    };
    let text = std::fs::read_to_string(config.cwd.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let script = json.get("scripts")?.get(name)?.as_str()?.to_owned();
    Some((name.clone(), script))
}

/// Arguments the user passes through to a script: everything after `--`.
pub fn passthrough_args(config: &RunConfig) -> Vec<String> {
    config
        .args
        .iter()
        .skip_while(|a| *a != "--")
        .skip(1)
        .cloned()
        .collect()
}

/// `go.mod` of `dir` or an ancestor: (module path, module directory).
pub fn go_module(dir: &Path) -> Option<(String, PathBuf)> {
    for d in dir.ancestors() {
        if let Ok(text) = std::fs::read_to_string(d.join("go.mod")) {
            let module = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("module"))
                .map(|m| m.trim().trim_matches('"').to_owned())
                .unwrap_or_default();
            return Some((module, d.to_path_buf()));
        }
    }
    None
}

/// A new empty directory below `parent` for one run's output; all but the newest
/// `keep` earlier ones are removed.
pub fn new_output_dir(parent: &Path, keep: usize) -> Result<PathBuf> {
    std::fs::create_dir_all(parent)?;
    let mut old: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(parent)?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| {
            let modified = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (modified, entry.path())
        })
        .collect();
    old.sort();
    let excess = old.len().saturating_sub(keep);
    for (_, dir) in old.into_iter().take(excess) {
        std::fs::remove_dir_all(dir).log_err();
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    for n in 0..1000 {
        let dir = parent.join(format!("{stamp}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("no free directory name in {}", parent.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::run_config as cfg;

    #[test]
    fn python_behind_another_program_is_not_taken_apart() {
        for (command, args) in [
            ("docker", vec!["run", "python", "app.py"]),
            ("make", vec!["pytest"]),
            ("cargo", vec!["run", "--", "python3"]),
        ] {
            assert!(
                python_command(&crate::tests::run_config(command, &args)).is_none(),
                "{command}"
            );
        }
    }

    #[test]
    fn names_and_pythons() {
        assert_eq!(program_name("/usr/bin/python3"), "python3");
        assert_eq!(program_name(r"C:\Py\python.exe"), "python");
        assert!(
            is_python("python3.12")
                && is_python("py")
                && !is_python("pytest")
                && !is_python("pythonista")
        );
    }

    #[test]
    fn splits_python_command_lines() {
        let p = python_command(&cfg(
            "/v/bin/python",
            &["-u", "-X", "utf8", "-m", "pytest", "t.py"],
        ))
        .unwrap();
        assert_eq!(p.interpreter, ["/v/bin/python", "-u", "-X", "utf8"]);
        assert_eq!(p.target, ["-m", "pytest", "t.py"]);
        assert_eq!(p.manager, None);

        let p = python_command(&cfg("uv", &["run", "pytest", "-k", "x"])).unwrap();
        assert_eq!(p.interpreter, ["uv", "run", "python"]);
        assert_eq!(p.target, ["-m", "pytest", "-k", "x"]);
        assert_eq!(p.manager.as_deref(), Some("uv"));

        // uv options stay with the runner; debugpy goes after the `python` it implies (#5874).
        let p = python_command(&cfg(
            "uv",
            &["run", "--with", "rich", "--no-sync", "main.py", "a"],
        ))
        .unwrap();
        assert_eq!(
            p.interpreter,
            ["uv", "run", "--with", "rich", "--no-sync", "python"]
        );
        assert_eq!(p.target, ["main.py", "a"]);
        let p = python_command(&cfg(
            "uv",
            &["run", "--project", "member", "--module", "app"],
        ))
        .unwrap();
        assert_eq!(
            p.interpreter,
            ["uv", "run", "--project", "member", "python"]
        );
        assert_eq!(p.target, ["-m", "app"]);
        let p = python_command(&cfg("uv", &["run", "--env-file", "x.py", "app.py"])).unwrap();
        assert_eq!(p.target, ["app.py"], "an option's value is not the script");
        assert_eq!(python_command(&cfg("uv", &["run", "ruff", "check"])), None);
        assert_eq!(python_command(&cfg("cargo", &["run", "main.py"])), None);

        let p = python_command(&cfg("python3", &["main.py", "a"])).unwrap();
        assert_eq!(p.target, ["main.py", "a"]);
        let p = python_command(&cfg("python3", &["-u", "-c", "print(1)", "a"])).unwrap();
        assert_eq!(
            (p.interpreter, p.target),
            (
                vec!["python3".to_owned(), "-u".into()],
                vec!["-c".into(), "print(1)".into(), "a".into()]
            )
        );

        if cfg!(unix) {
            let p = python_command(&cfg("/v/bin/pytest", &[])).unwrap();
            assert!(p.interpreter[0].starts_with("/v/bin/python"));
        }
        assert!(python_command(&cfg("cargo", &["test"])).is_none());
    }

    #[test]
    fn keeps_the_newest_output_directories() {
        let parent = tempfile::tempdir().unwrap();
        let first = new_output_dir(parent.path(), 2).unwrap();
        let second = new_output_dir(parent.path(), 2).unwrap();
        assert_ne!(first, second);
        for _ in 0..3 {
            assert!(new_output_dir(parent.path(), 2).unwrap().is_dir());
        }
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn probes_run_in_the_folder_and_environment_of_the_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg("sh", &[]);
        c.cwd = dir.path().to_path_buf();
        c.env.insert("PROBED".into(), "yes".into());
        let run = |script: &str| probe(&["sh".into(), "-c".into(), script.into()], &c);
        assert!(run("test \"$PROBED\" = yes"));
        assert!(!run("exit 3"));
        assert!(!probe(&["no-such-tool-at-all".into()], &c));
        assert!(!probe(&[], &c));
    }

    #[test]
    fn reads_scripts_and_modules() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        let mut c = cfg("pnpm", &["run", "test", "--", "a.test.ts"]);
        c.cwd = dir.path().to_path_buf();
        assert_eq!(npm_script(&c), Some(("test".into(), "vitest run".into())));
        assert_eq!(passthrough_args(&c), ["a.test.ts"]);
        std::fs::write(
            dir.path().join("go.mod"),
            "module example.com/m\n\ngo 1.22\n",
        )
        .unwrap();
        let sub = dir.path().join("pkg");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(
            go_module(&sub),
            Some(("example.com/m".into(), dir.path().to_path_buf()))
        );
    }
}

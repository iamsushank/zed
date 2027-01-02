//! Which profiler runs a task, and how its command line changes.

use crate::ProfileSpec;
use run_tool::{Prepared, RunConfig, wrap};
use std::path::Path;
use wrap::program_name;

pub(crate) type ProfilePrepared = Prepared<ProfileSpec>;

const PYTHON_LAUNCHER: &str = include_str!("python_profile.py");

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn unsupported(reason: impl Into<String>) -> ProfilePrepared {
    Prepared::Unsupported {
        reason: reason.into(),
    }
}

fn is_node(program: &str) -> bool {
    matches!(
        program,
        "node" | "npx" | "tsx" | "ts-node" | "npm" | "pnpm" | "yarn" | "jest" | "vitest"
    )
}

/// Whether a profiler is known for `config`. Cheap: [`prepare`] decides for real.
pub(crate) fn supports(config: &RunConfig) -> bool {
    is_node(&program_name(&config.command))
        || wrap::python_command(config).is_some_and(|python| !python.target.is_empty())
}

/// How to run `config` under a profiler. `out` is an empty directory for the profile.
pub(crate) fn prepare(root: &Path, config: &RunConfig, out: &Path) -> ProfilePrepared {
    let program = program_name(&config.command);
    match program.as_str() {
        program if is_node(program) => node(root, config, out),
        "bun" | "deno" => unsupported(format!("Profiling {program} programs is not supported.")),
        _ => match wrap::python_command(config) {
            Some(python) => cprofile(config, out, python),
            None => unsupported(format!("No profiler is known for '{}'.", config.name)),
        },
    }
}

fn node(root: &Path, config: &RunConfig, out: &Path) -> ProfilePrepared {
    let mut launch = config.clone();
    let existing = config
        .env
        .get("NODE_OPTIONS")
        .cloned()
        .or_else(|| std::env::var("NODE_OPTIONS").ok())
        .unwrap_or_default();
    // Every Node.js process of the run writes a profile when it exits.
    let options = format!("--cpu-prof --cpu-prof-dir={}", quote_option(&path(out)));
    launch.env.insert(
        "NODE_OPTIONS".to_string(),
        format!("{existing} {options}").trim().to_string(),
    );
    Prepared::Ready {
        launch: Box::new(launch),
        report: ProfileSpec::CpuProfiles {
            dir: out.to_path_buf(),
            root: root.to_path_buf(),
        },
    }
}

/// `NODE_OPTIONS` is split on spaces; a quoted part may have them, and `\` escapes there.
fn quote_option(value: &str) -> String {
    if value.contains(' ') {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_owned()
    }
}

/// Runs the script, module or `-c` code under cProfile with the task's own interpreter
/// (`uv run python`, a virtualenv's) through `python_profile.py`, written to `out`.
/// `python -m cProfile` would end every run with exit code 0, take no `-c` and not run a
/// module as `__main__`. The profile is written when the program ends, also when Ctrl+C
/// interrupts it.
fn cprofile(config: &RunConfig, out: &Path, python: wrap::PythonCommand) -> ProfilePrepared {
    if python.target.is_empty() {
        return unsupported("Profiling needs a Python script or module to run.");
    }
    let launcher = out.join("python_profile.py");
    if let Err(error) = std::fs::write(&launcher, PYTHON_LAUNCHER) {
        return unsupported(format!("Cannot write {}: {error}", launcher.display()));
    }
    let mut words = python
        .interpreter
        .into_iter()
        .chain([path(&launcher), path(out)])
        .chain(python.target);
    let Some(command) = words.next() else {
        return unsupported("Profiling needs a Python interpreter.");
    };
    Prepared::Ready {
        launch: Box::new(RunConfig {
            command,
            args: words.collect(),
            ..config.clone()
        }),
        report: ProfileSpec::PythonRun {
            dir: out.to_path_buf(),
            root: config.cwd.clone(),
        },
    }
}

#[cfg(test)]
#[allow(
    clippy::disallowed_methods,
    reason = "these tests run real programs and have no executor to block"
)]
mod tests {
    use super::*;
    use crate::{MethodStat, Profile, collect};
    use std::process::{Command, Stdio};

    fn config(cwd: &Path, command: &str, args: &[&str]) -> RunConfig {
        RunConfig {
            name: "run".to_string(),
            command: command.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: cwd.to_path_buf(),
            env: Default::default(),
        }
    }

    fn ready(prepared: ProfilePrepared) -> (RunConfig, ProfileSpec) {
        match prepared {
            Prepared::Ready { launch, report } => (*launch, report),
            Prepared::Unsupported { reason } => panic!("unsupported: {reason}"),
            Prepared::MissingTool { message, .. } => panic!("missing: {message}"),
        }
    }

    /// The process of a prepared run. `None` when the program is not on this machine.
    fn command(launch: &RunConfig) -> Option<Command> {
        wrap::find_executable(&launch.command, launch)?;
        let mut command = Command::new(&launch.command);
        command
            .args(&launch.args)
            .envs(launch.env.iter())
            .current_dir(&launch.cwd)
            .stdout(Stdio::piped());
        Some(command)
    }

    fn method<'a>(profile: &'a Profile, name: &str) -> &'a MethodStat {
        profile
            .methods
            .iter()
            .find(|method| profile.frames[method.frame as usize].name == name)
            .unwrap_or_else(|| panic!("no {name}"))
    }

    fn python_fixture() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures")
            .canonicalize()
            .unwrap()
    }

    #[test]
    fn knows_the_programs_it_can_profile() {
        let cwd = Path::new("/p");
        for (command, args, expected) in [
            ("node", vec!["app.js"], true),
            ("npm", vec!["exec", "--", "vitest", "run"], true),
            ("pnpm", vec!["run", "build"], true),
            ("python3", vec!["-m", "pytest"], true),
            ("uv", vec!["run", "python", "app.py"], true),
            ("pytest", vec!["test_a.py"], true),
            ("python3", vec![], false),
            ("cargo", vec!["run"], false),
            ("go", vec!["test"], false),
            ("bun", vec!["app.ts"], false),
        ] {
            let config = config(cwd, command, &args);
            assert_eq!(supports(&config), expected, "{command} {args:?}");
        }
    }

    #[test]
    fn node_gets_its_options_next_to_the_existing_ones() {
        let out = tempfile::tempdir().unwrap();
        let spaced = out.path().join("a b");
        let mut config = config(Path::new("/p"), "npm", &["run", "build"]);
        config
            .env
            .insert("NODE_OPTIONS".to_string(), "--no-warnings".to_string());
        let (launch, report) = ready(prepare(Path::new("/p"), &config, &spaced));
        assert_eq!(launch.args, config.args);
        assert_eq!(
            launch.env["NODE_OPTIONS"],
            format!(
                "--no-warnings --cpu-prof --cpu-prof-dir=\"{}\"",
                spaced.display().to_string().replace('\\', "\\\\")
            )
        );
        assert_eq!(
            report,
            ProfileSpec::CpuProfiles {
                dir: spaced,
                root: "/p".into()
            }
        );
    }

    #[test]
    fn unsupported_programs_say_why() {
        let out = tempfile::tempdir().unwrap();
        for (command, says) in [("bun", "bun programs"), ("make", "No profiler is known")] {
            let config = config(Path::new("/p"), command, &["x"]);
            match prepare(Path::new("/p"), &config, out.path()) {
                Prepared::Unsupported { reason } => assert!(reason.contains(says), "{reason}"),
                _ => panic!("{command} is not supported"),
            }
        }
    }

    #[test]
    fn a_real_node_run_is_profiled() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        std::fs::write(
            root.join("app.js"),
            "function busy() {\n  let n = 0;\n  const end = Date.now() + 150;\n  while (Date.now() < end) n += Math.sqrt(n);\n  return n;\n}\nbusy();\n",
        )
        .unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"app","scripts":{"work":"node app.js"}}"#,
        )
        .unwrap();
        for (program, args) in [("node", vec!["app.js"]), ("npm", vec!["run", "work"])] {
            let parent = tempfile::tempdir().unwrap();
            let out = parent.path().join("with space");
            std::fs::create_dir(&out).unwrap();
            let config = config(&root, program, &args);
            let (launch, report) = ready(prepare(&root, &config, &out));
            let Some(mut command) = command(&launch) else {
                return;
            };
            assert!(command.output().unwrap().status.success());
            let profile = collect(&report).unwrap();
            let busy = method(&profile, "busy");
            assert!(busy.total > 50., "{program}: {}", busy.total);
            let frame = &profile.frames[busy.frame as usize];
            assert_eq!(frame.file.as_deref(), Some(root.join("app.js").as_path()));
            assert_eq!(frame.line, Some(0));
            // The package manager's own process is left out.
            assert!(
                !profile.frames.iter().any(|frame| frame
                    .file
                    .as_ref()
                    .is_some_and(|file| file.components().any(|c| c.as_os_str() == "npm"))),
                "{program}"
            );
        }
    }

    #[test]
    fn a_finished_python_run_maps_functions_to_the_fixture() {
        let out = tempfile::tempdir().unwrap();
        let fixture = python_fixture();
        let config = config(&fixture, "python3", &["cpu_heavy.py"]);
        let (launch, report) = ready(prepare(&fixture, &config, out.path()));
        let Some(mut command) = command(&launch) else {
            return;
        };
        assert!(command.output().unwrap().status.success());
        let profile = collect(&report).unwrap();
        let fib = method(&profile, "fib");
        // fib(22): 57,313 calls, one of them not recursive.
        assert_eq!((fib.calls, fib.primitive_calls), (Some(57313.0), Some(1.0)));
        let frame = &profile.frames[fib.frame as usize];
        assert_eq!(
            frame.file.as_deref(),
            Some(fixture.join("cpu_heavy.py").as_path())
        );
        assert_eq!(frame.line, Some(9), "def fib is on line 10");
        let main = method(&profile, "main");
        let checksum = method(&profile, "checksum");
        assert!(main.total >= checksum.total && checksum.total > 0.0);
        assert!(
            profile
                .calls
                .iter()
                .any(|edge| edge.caller == main.frame && edge.callee == fib.frame)
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_interrupted_python_run_still_writes_its_profile() {
        use std::io::{BufRead as _, BufReader};
        use std::os::unix::process::CommandExt as _;

        let out = tempfile::tempdir().unwrap();
        let fixture = python_fixture();
        let config = config(&fixture, "python3", &["cpu_heavy.py", "--loop"]);
        let (launch, report) = ready(prepare(&fixture, &config, out.path()));
        let Some(mut command) = command(&launch) else {
            return;
        };
        // A script that runs the tests in the background makes them ignore this signal, and
        // the started program would inherit that.
        unsafe {
            command.pre_exec(|| {
                if libc::signal(libc::SIGINT, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        for marker in ["done", "looped"] {
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), marker);
        }
        assert!(
            Command::new("kill")
                .args(["-INT", &child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        child.wait().unwrap();
        let profile = collect(&report).unwrap();
        // One completed fib(22) followed by one completed fib(18).
        assert!(method(&profile, "fib").calls.unwrap() >= 65_674.0);
    }

    #[test]
    fn the_exit_code_and_c_code_of_python_are_kept() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let code = "import sys\ndef work(): return sum(range(9))\nwork()\nsys.exit(3)";
        let config = config(project.path(), "python3", &["-c", code]);
        let (launch, report) = ready(prepare(project.path(), &config, out.path()));
        let Some(mut command) = command(&launch) else {
            return;
        };
        assert_eq!(command.output().unwrap().status.code(), Some(3));
        let profile = collect(&report).unwrap();
        assert_eq!(method(&profile, "work (<string>:2)").calls, Some(1.0));
    }

    #[test]
    fn a_python_module_stays_main_so_pickling_finds_its_functions() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(
            project.path().join("pooled.py"),
            "import atexit, multiprocessing as mp, pickle\n\ndef square(x):\n    return x * x\n\nif __name__ == '__main__':\n    with mp.get_context('spawn').Pool(2) as pool:\n        print(pool.map(square, [1, 2, 3]))\n    atexit.register(lambda: print(len(pickle.dumps(square)) > 0))\n",
        )
        .unwrap();
        let out = tempfile::tempdir().unwrap();
        let config = config(project.path(), "python3", &["-m", "pooled"]);
        let (launch, report) = ready(prepare(project.path(), &config, out.path()));
        let Some(mut command) = command(&launch) else {
            return;
        };
        let output = command.output().unwrap();
        let printed = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_eq!(printed.lines().collect::<Vec<_>>(), ["[1, 4, 9]", "True"]);
        assert!(output.status.success());
        collect(&report).unwrap();
    }
}

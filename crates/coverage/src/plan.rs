//! Which coverage tool runs a task, and how its command line changes.

use crate::CoverageReportSpec;
use run_tool::{Prepared, RunConfig, wrap};
use std::path::Path;
use wrap::program_name;

pub(crate) type CoveragePrepared = Prepared<CoverageReportSpec>;

fn s(v: &str) -> String {
    v.to_owned()
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn unsupported(reason: impl Into<String>) -> CoveragePrepared {
    Prepared::Unsupported {
        reason: reason.into(),
    }
}

fn missing(tool: &str, message: &str, install: Vec<String>) -> CoveragePrepared {
    Prepared::MissingTool {
        tool: s(tool),
        message: s(message),
        install: Some(install),
        homepage: None,
    }
}

fn ready(
    config: &RunConfig,
    command: String,
    args: Vec<String>,
    report: CoverageReportSpec,
) -> CoveragePrepared {
    Prepared::Ready {
        launch: Box::new(RunConfig {
            command,
            args,
            ..config.clone()
        }),
        report,
    }
}

/// Whether a coverage tool is known for `config`. Cheap: [`prepare`] decides for real.
pub(crate) fn supports(config: &RunConfig) -> bool {
    let first = config.args.first().map(String::as_str).unwrap_or_default();
    match program_name(&config.command).as_str() {
        "cargo" => {
            let sub = config.args.iter().find(|arg| !arg.starts_with('+'));
            sub.is_some_and(|sub| matches!(sub.as_str(), "test" | "run" | "nextest"))
        }
        "go" => first == "test",
        // Only its text tells whether a script runs tests, and that is in a file.
        "npm" | "pnpm" | "yarn" | "bun" => {
            js_runner_position(&config.args).is_some()
                || config.args.iter().any(|arg| arg.contains("test"))
        }
        "npx" | "pnpx" | "bunx" => js_runner_position(&config.args).is_some(),
        "jest" | "vitest" => true,
        _ => wrap::python_command(config).is_some_and(|python| !python.target.is_empty()),
    }
}

/// How to run `config` with coverage. `out` is an empty directory for the run's
/// data. Probes tools, so call it from a background thread.
pub(crate) fn prepare(root: &Path, config: &RunConfig, out: &Path) -> CoveragePrepared {
    let program = program_name(&config.command);
    let first = config.args.first().map(String::as_str).unwrap_or_default();
    match program.as_str() {
        "cargo" => cargo(config, out),
        "go" if first == "test" => go(config, out),
        "go" => unsupported(
            "Go coverage is collected by `go test`; run a test configuration with coverage.",
        ),
        "npm" | "pnpm" | "yarn" | "bun" | "npx" | "pnpx" | "bunx" | "jest" | "vitest" => {
            javascript(root, config, out)
        }
        _ => match wrap::python_command(config) {
            Some(py) => python(config, out, py),
            None => unsupported(format!(
                "No coverage runner is known for '{}'.",
                config.name
            )),
        },
    }
}

fn cargo(config: &RunConfig, out: &Path) -> CoveragePrepared {
    // `cargo +nightly test …`: the toolchain stays in front.
    let toolchain: Vec<String> = config
        .args
        .iter()
        .take_while(|a| a.starts_with('+'))
        .cloned()
        .collect();
    let mut rest = config.args.iter().skip(toolchain.len());
    let Some(sub) = rest
        .next()
        .filter(|s| matches!(s.as_str(), "test" | "run" | "nextest"))
    else {
        return unsupported(
            "Coverage runs `cargo test`, `cargo run` or `cargo nextest` configurations.",
        );
    };
    let probe: Vec<String> = std::iter::once(config.command.clone())
        .chain(toolchain.iter().cloned())
        .chain([s("llvm-cov"), s("--version")])
        .collect();
    if !wrap::probe(&probe, config) {
        return missing(
            "cargo-llvm-cov",
            "Rust coverage needs cargo-llvm-cov (and the llvm-tools-preview rustup component).",
            vec![s("cargo"), s("install"), s("cargo-llvm-cov")],
        );
    }
    let lcov = out.join("lcov.info");
    let mut args = toolchain;
    args.extend([
        s("llvm-cov"),
        sub.clone(),
        s("--lcov"),
        s("--output-path"),
        path(&lcov),
    ]);
    args.extend(rest.cloned());
    let report = CoverageReportSpec::Lcov {
        runner: s("cargo-llvm-cov"),
        path: lcov,
        base: config.cwd.clone(),
    };
    ready(config, config.command.clone(), args, report)
}

fn go(config: &RunConfig, out: &Path) -> CoveragePrepared {
    let profile = out.join("cover.out");
    let mut args = vec![s("test"), format!("-coverprofile={}", path(&profile))];
    args.extend(config.args.iter().skip(1).cloned());
    let (module, module_dir) =
        wrap::go_module(&config.cwd).unwrap_or_else(|| (String::new(), config.cwd.clone()));
    let report = CoverageReportSpec::GoProfile {
        path: profile,
        module,
        module_dir,
    };
    ready(config, config.command.clone(), args, report)
}

/// `npm install -D x` / `pnpm add -D x`.
fn add_dev(pm: &str, package: &str) -> Vec<String> {
    let verb = if pm == "npm" { "install" } else { "add" };
    vec![s(pm), s(verb), s("-D"), s(package)]
}

const SHELL_META: &[char] = &['&', '|', ';', '<', '>', '$', '`', '"', '\'', '(', ')'];

/// Position of the test runner in `npm exec -- vitest run`, `npx jest`, `bun x jest`.
fn js_runner_position(args: &[String]) -> Option<usize> {
    let position = args
        .iter()
        .position(|arg| matches!(arg.as_str(), "vitest" | "jest"))?;
    args.iter()
        .take(position)
        .all(|arg| matches!(arg.as_str(), "exec" | "x" | "dlx" | "run") || arg.starts_with('-'))
        .then_some(position)
}

/// The arguments that turn coverage on, or the provider package Vitest lacks.
fn js_coverage_args(
    runner: &str,
    package_manager: &str,
    root: &Path,
    config: &RunConfig,
    out: &Path,
) -> Result<Vec<String>, Box<CoveragePrepared>> {
    if runner == "jest" {
        return Ok(vec![
            s("--coverage"),
            s("--coverageReporters=lcov"),
            format!("--coverageDirectory={}", path(out)),
        ]);
    }
    let dir = &config.cwd;
    if !wrap::node_package("@vitest/coverage-v8", dir, root)
        && !wrap::node_package("@vitest/coverage-istanbul", dir, root)
    {
        // The provider must match the installed vitest exactly.
        let provider = match wrap::node_package_version("vitest", dir, root) {
            Some(v) => format!("@vitest/coverage-v8@{v}"),
            None => s("@vitest/coverage-v8"),
        };
        return Err(Box::new(missing(
            "@vitest/coverage-v8",
            "Vitest coverage needs a coverage provider package.",
            add_dev(package_manager, &provider),
        )));
    }
    Ok(vec![
        s("--coverage.enabled=true"),
        s("--coverage.reporter=lcov"),
        format!("--coverage.reportsDirectory={}", path(out)),
        // Vitest writes no report for failing tests by default.
        s("--coverage.reportOnFailure=true"),
    ])
}

fn javascript(root: &Path, config: &RunConfig, out: &Path) -> CoveragePrepared {
    let program = program_name(&config.command);
    let package_manager = match program.as_str() {
        "pnpm" | "pnpx" => "pnpm",
        "yarn" => "yarn",
        "bun" | "bunx" => "bun",
        _ => "npm",
    };
    let report = |runner: &str| CoverageReportSpec::Lcov {
        runner: s(runner),
        path: out.join("lcov.info"),
        base: config.cwd.clone(),
    };

    let direct = match program.as_str() {
        "jest" | "vitest" => Some(program.as_str()),
        _ => js_runner_position(&config.args)
            .and_then(|position| config.args.get(position))
            .map(String::as_str),
    };
    if let Some(runner) = direct {
        let coverage_args = match js_coverage_args(runner, package_manager, root, config, out) {
            Ok(args) => args,
            Err(missing) => return *missing,
        };
        let mut args = config.args.clone();
        args.extend(coverage_args);
        return ready(config, config.command.clone(), args, report(runner));
    }

    let Some((name, script)) = wrap::npm_script(config) else {
        return unsupported("Coverage runs package.json scripts that use Vitest or Jest.");
    };
    let tokens: Vec<&str> = script.split_whitespace().collect();
    let Some(runner_at) = tokens.iter().position(|t| matches!(*t, "vitest" | "jest")) else {
        return unsupported(format!(
            "The '{name}' script does not run Vitest or Jest: {script}"
        ));
    };
    let (before, rest) = tokens.split_at(runner_at);
    let Some((runner, runner_args)) = rest.split_first() else {
        return unsupported(format!("The '{name}' script is empty."));
    };
    let coverage_args = match js_coverage_args(runner, package_manager, root, config, out) {
        Ok(args) => args,
        Err(missing) => return *missing,
    };
    // A plain `vitest run …` script runs the runner directly, so its arguments need no `--` games.
    let simple = !script.contains(SHELL_META)
        && before.iter().all(|t| matches!(*t, "npx" | "pnpm" | "exec"));
    if simple && let Some(bin) = wrap::node_bin(runner, &config.cwd, root) {
        let mut args: Vec<String> = runner_args.iter().map(|t| s(t)).collect();
        args.extend(wrap::passthrough_args(config));
        args.extend(coverage_args);
        return ready(config, path(&bin), args, report(runner));
    }
    let mut args = config.args.clone();
    if !args.iter().any(|a| a == "--") {
        args.push(s("--"));
    }
    args.extend(coverage_args);
    ready(config, config.command.clone(), args, report(runner))
}

fn python(config: &RunConfig, out: &Path, py: wrap::PythonCommand) -> CoveragePrepared {
    if py.target.is_empty() {
        return unsupported("Coverage needs a Python script or module to run.");
    }
    let mut config = config.clone();
    let data = out.join(".coverage");
    config.env.insert(s("COVERAGE_FILE"), path(&data));
    let with = |extra: &[&str]| -> Vec<String> {
        py.interpreter
            .iter()
            .cloned()
            .chain(extra.iter().map(|e| s(e)))
            .collect()
    };
    if !wrap::probe(&with(&["-m", "coverage", "--version"]), &config) {
        let install = match py.manager.as_deref() {
            Some("uv") => vec![s("uv"), s("add"), s("--dev"), s("coverage")],
            Some("poetry") => vec![s("poetry"), s("add"), s("--group"), s("dev"), s("coverage")],
            Some("pdm") => vec![s("pdm"), s("add"), s("-d"), s("coverage")],
            _ => with(&["-m", "pip", "install", "coverage"]),
        };
        return missing(
            "coverage",
            "Python coverage needs coverage.py in the project's interpreter.",
            install,
        );
    }
    let lcov = out.join("lcov.info");
    let mut argv = with(&["-m", "coverage", "run", "--branch"]).into_iter();
    let command = argv.next().unwrap_or_default();
    let args = argv.chain(py.target.iter().cloned()).collect();
    let report = CoverageReportSpec::Exported {
        runner: s("coverage.py"),
        // `--fail-under=0`: a `[report] fail_under` the run misses must not lose its report.
        argv: with(&[
            "-m",
            "coverage",
            "lcov",
            "--fail-under=0",
            "-o",
            &path(&lcov),
        ]),
        cwd: config.cwd.clone(),
        env: config.env.clone(),
        lcov,
    };
    ready(&config, command, args, report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use collections::HashMap;

    fn cfg(root: &Path, command: &str, args: &[&str]) -> RunConfig {
        RunConfig {
            name: "t".into(),
            command: command.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            cwd: root.to_path_buf(),
            env: HashMap::default(),
        }
    }

    fn launch(p: &CoveragePrepared) -> (&RunConfig, &CoverageReportSpec) {
        match p {
            Prepared::Ready { launch, report } => (launch, report),
            other => panic!("not ready: {other:?}"),
        }
    }

    fn install(p: &CoveragePrepared) -> Vec<&str> {
        match p {
            Prepared::MissingTool {
                install: Some(install),
                ..
            } => install.iter().map(String::as_str).collect(),
            other => panic!("nothing is missing: {other:?}"),
        }
    }

    #[test]
    fn go_test_gets_a_cover_profile() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("go.mod"), "module example.com/m\n").unwrap();
        let out = dir.path().join("out");
        let config = cfg(dir.path(), "go", &["test", "-run", "^TestAdd$", "./calc"]);
        let p = prepare(dir.path(), &config, &out);
        let (l, report) = launch(&p);
        assert_eq!(l.args[0], "test");
        assert!(l.args[1].starts_with("-coverprofile="));
        assert_eq!(&l.args[2..], ["-run", "^TestAdd$", "./calc"]);
        assert_eq!(
            report,
            &CoverageReportSpec::GoProfile {
                path: out.join("cover.out"),
                module: "example.com/m".into(),
                module_dir: dir.path().to_path_buf(),
            }
        );
        assert!(matches!(
            prepare(dir.path(), &cfg(dir.path(), "go", &["run", "."]), &out),
            Prepared::Unsupported { .. }
        ));
    }

    /// Go comes with coverage, so where it is installed the whole way is checked.
    #[test]
    fn a_real_go_test_run_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for (name, text) in [
            ("go.mod", "module example.com/m\n\ngo 1.20\n"),
            (
                "calc.go",
                "package m\n\nfunc Abs(n int) int {\n\tif n < 0 {\n\t\treturn -n\n\t}\n\treturn n\n}\n",
            ),
            (
                "calc_test.go",
                "package m\n\nimport \"testing\"\n\nfunc TestAbs(t *testing.T) {\n\tif Abs(2) != 2 {\n\t\tt.Fail()\n\t}\n}\n",
            ),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        let out = root.join("out dir");
        std::fs::create_dir(&out).unwrap();
        let p = prepare(&root, &cfg(&root, "go", &["test", "./..."]), &out);
        let (l, report) = launch(&p);
        #[allow(clippy::disallowed_methods)]
        let output = std::process::Command::new(&l.command)
            .args(&l.args)
            .current_dir(&l.cwd)
            .output();
        let Ok(output) = output else {
            eprintln!("skipped: go is not installed");
            return;
        };
        assert!(output.status.success(), "{output:?}");
        let suite = crate::collect(report).unwrap();
        let [file] = suite.files.as_slice() else {
            panic!("{suite:?}")
        };
        assert_eq!(file.path, root.join("calc.go"));
        let hits = |line: u32| file.lines.iter().find(|l| l.line == line).unwrap().hits;
        assert_eq!((hits(4), hits(6)), (0, 1));
    }

    #[test]
    fn vitest_scripts_run_the_runner_with_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"vitest run","t2":"tsc && jest","build":"tsc"}}"#,
        )
        .unwrap();
        let config = cfg(root, "pnpm", &["run", "test", "--", "a.test.ts"]);
        // No provider package: install hint.
        assert_eq!(
            install(&prepare(root, &config, root)),
            ["pnpm", "add", "-D", "@vitest/coverage-v8"]
        );
        // ... pinned to the installed vitest.
        let vitest = root.join("node_modules/vitest");
        std::fs::create_dir_all(&vitest).unwrap();
        std::fs::write(vitest.join("package.json"), r#"{"version":"2.1.9"}"#).unwrap();
        assert_eq!(
            install(&prepare(root, &config, root)),
            ["pnpm", "add", "-D", "@vitest/coverage-v8@2.1.9"]
        );
        let pkg = root.join("node_modules/@vitest/coverage-v8");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("package.json"), "{}").unwrap();
        let bin = root.join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(
            bin.join(if cfg!(windows) {
                "vitest.cmd"
            } else {
                "vitest"
            }),
            "",
        )
        .unwrap();
        let p = prepare(root, &config, root);
        let (l, _) = launch(&p);
        assert!(l.command.contains("node_modules"));
        assert_eq!(&l.args[..2], ["run", "a.test.ts"]);
        assert!(l.args.contains(&"--coverage.reporter=lcov".to_owned()));

        // A compound script: arguments go after `--`.
        let p = prepare(root, &cfg(root, "npm", &["run", "t2"]), root);
        let (l, _) = launch(&p);
        assert_eq!(l.command, "npm");
        assert_eq!(&l.args[..3], ["run", "t2", "--"]);
        assert!(l.args.contains(&"--coverage".to_owned()));

        assert!(matches!(
            prepare(root, &cfg(root, "npm", &["run", "build"]), root),
            Prepared::Unsupported { .. }
        ));
    }

    #[test]
    fn gutter_commands_of_each_package_manager_get_coverage() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let out = root.join("out");
        for (command, args) in [
            ("npm", vec!["exec", "--", "jest", "a.test.ts"]),
            ("pnpm", vec!["exec", "--", "jest", "a.test.ts"]),
            ("yarn", vec!["exec", "--", "jest", "a.test.ts"]),
            ("yarn", vec!["jest", "a.test.ts"]),
            ("bun", vec!["x", "jest", "a.test.ts"]),
            ("npx", vec!["jest", "a.test.ts"]),
            ("jest", vec!["a.test.ts"]),
        ] {
            let config = cfg(root, command, &args);
            assert!(supports(&config), "{command} {args:?}");
            let p = prepare(root, &config, &out);
            let (l, report) = launch(&p);
            assert_eq!(l.command, command);
            assert_eq!(l.args[..args.len()], args);
            assert_eq!(
                l.args[args.len()..],
                [
                    s("--coverage"),
                    s("--coverageReporters=lcov"),
                    format!("--coverageDirectory={}", path(&out)),
                ]
            );
            assert!(
                matches!(report, CoverageReportSpec::Lcov { runner, path, .. }
                    if runner == "jest" && *path == out.join("lcov.info"))
            );
        }
        for (command, manager) in [("npm", "npm"), ("yarn", "yarn"), ("bun", "bun")] {
            let config = cfg(root, command, &["exec", "--", "vitest", "run"]);
            assert_eq!(install(&prepare(root, &config, &out))[0], manager);
        }
    }

    #[test]
    fn cargo_without_llvm_cov_suggests_installing_it() {
        let dir = tempfile::tempdir().unwrap();
        // A program that isn't there: the probe fails.
        let cargo = dir.path().join("cargo");
        let config = cfg(dir.path(), &cargo.to_string_lossy(), &["test"]);
        assert_eq!(
            install(&prepare(dir.path(), &config, dir.path())),
            ["cargo", "install", "cargo-llvm-cov"]
        );
        assert!(matches!(
            prepare(
                dir.path(),
                &cfg(dir.path(), "cargo", &["build"]),
                dir.path()
            ),
            Prepared::Unsupported { .. }
        ));
    }

    #[cfg(unix)]
    fn executable(path: &Path, text: &str) -> String {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn cargo_runs_under_llvm_cov() {
        let dir = tempfile::tempdir().unwrap();
        let cargo = executable(&dir.path().join("cargo"), "#!/bin/sh\nexit 0\n");
        let config = cfg(
            dir.path(),
            &cargo,
            &["+nightly", "test", "-p", "x", "--", "name"],
        );
        let p = prepare(dir.path(), &config, dir.path());
        let (l, _) = launch(&p);
        let lcov = path(&dir.path().join("lcov.info"));
        assert_eq!(
            l.args,
            [
                "+nightly",
                "llvm-cov",
                "test",
                "--lcov",
                "--output-path",
                &lcov,
                "-p",
                "x",
                "--",
                "name"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn python_runs_under_coverage_and_exports_its_data() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Stands in for an interpreter that has coverage.py.
        let python = executable(
            &root.join("python3"),
            "#!/bin/sh\nif [ \"$3\" = lcov ]; then\n  test -n \"$COVERAGE_FILE\" || exit 1\n  printf 'SF:a.py\\nDA:1,1\\nDA:2,0\\nend_of_record\\n' > \"$6\"\nfi\n",
        );
        let config = cfg(root, &python, &["-u", "-m", "pytest", "a.py"]);
        assert!(supports(&config));
        let p = prepare(root, &config, root);
        let (l, report) = launch(&p);
        assert_eq!(
            l.args,
            [
                "-u", "-m", "coverage", "run", "--branch", "-m", "pytest", "a.py"
            ]
        );
        assert_eq!(l.env["COVERAGE_FILE"], path(&root.join(".coverage")));

        // The stand-in writes no report when its arguments start with an option.
        assert!(matches!(
            crate::collect(report),
            Err(error) if error.to_string().contains("exporting")
        ));

        let config = cfg(root, &python, &["-m", "pytest", "a.py"]);
        let p = prepare(root, &config, root);
        let suite = crate::collect(launch(&p).1).unwrap();
        assert_eq!(suite.runner, "coverage.py");
        assert_eq!(suite.files[0].path, root.join("a.py"));
        assert_eq!(
            (suite.files[0].lines_covered, suite.files[0].lines_total),
            (1, 2)
        );
        let without = cfg(root, &path(&root.join("none")), &["-m", "pytest"]);
        assert!(!supports(&without));
        let mut without_path = cfg(root, "uv", &["run", "no-such-python-here.py"]);
        without_path.env.insert("PATH".into(), path(root));
        assert_eq!(
            install(&prepare(root, &without_path, root)),
            ["uv", "add", "--dev", "coverage"]
        );
    }

    #[test]
    fn unknown_commands_are_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let config = cfg(dir.path(), "make", &["all"]);
        assert!(!supports(&config));
        assert!(matches!(
            prepare(dir.path(), &config, dir.path()),
            Prepared::Unsupported { .. }
        ));
    }
}

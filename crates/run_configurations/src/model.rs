use std::path::PathBuf;

use collections::HashMap;
use task::{BeforeLaunchTask, DebugScenario, TaskTemplate};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RunConfigurationType {
    GoBuild,
    GoTest,
    Cargo,
    ShellScript,
    Npm,
    Debug,
    Generic,
}

impl RunConfigurationType {
    pub const ALL: &'static [Self] = &[
        Self::GoBuild,
        Self::GoTest,
        Self::Cargo,
        Self::ShellScript,
        Self::Npm,
        Self::Debug,
        Self::Generic,
    ];

    pub const CREATABLE: &'static [Self] = &[
        Self::GoBuild,
        Self::GoTest,
        Self::Cargo,
        Self::ShellScript,
        Self::Npm,
        Self::Generic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::GoBuild => "Go Build",
            Self::GoTest => "Go Test",
            Self::Cargo => "Cargo",
            Self::ShellScript => "Shell Script",
            Self::Npm => "npm",
            Self::Debug => "Debug",
            Self::Generic => "Other",
        }
    }

    pub fn default_name(self) -> &'static str {
        match self {
            Self::GoBuild => "go build",
            Self::GoTest => "go test",
            Self::Cargo => "cargo run",
            Self::ShellScript => "Shell Script",
            Self::Npm => "npm run",
            Self::Debug => "Debug",
            Self::Generic => "Unnamed",
        }
    }

    pub fn sort_order(self) -> u8 {
        match self {
            Self::GoBuild => 0,
            Self::GoTest => 1,
            Self::Cargo => 2,
            Self::ShellScript => 3,
            Self::Npm => 4,
            Self::Debug => 5,
            Self::Generic => 6,
        }
    }

    pub fn is_debug(self) -> bool {
        matches!(self, Self::Debug)
    }

    pub fn default_kind(self) -> RunConfigurationKind {
        match self {
            Self::GoBuild => RunConfigurationKind::GoBuild(GoBuildConfig::default()),
            Self::GoTest => RunConfigurationKind::GoTest(GoTestConfig::default()),
            Self::Cargo => RunConfigurationKind::Cargo(CargoConfig::default()),
            Self::ShellScript => RunConfigurationKind::ShellScript(ShellScriptConfig::default()),
            Self::Npm => RunConfigurationKind::Npm(NpmConfig::default()),
            Self::Debug => RunConfigurationKind::Debug(DebugConfig::default()),
            Self::Generic => RunConfigurationKind::Generic(GenericConfig::default()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ConfigurationScope {
    #[default]
    Project,
    Global,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GoRunKind {
    #[default]
    Package,
    File,
    Directory,
}

impl GoRunKind {
    pub const ALL: &'static [Self] = &[Self::Package, Self::File, Self::Directory];

    pub fn label(self) -> &'static str {
        match self {
            Self::Package => "Package",
            Self::File => "File",
            Self::Directory => "Directory",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoBuildConfig {
    pub run_kind: GoRunKind,
    pub target: String,
    pub program_args: Vec<String>,
    pub go_tool_args: Vec<String>,
}

impl Default for GoBuildConfig {
    fn default() -> Self {
        Self {
            run_kind: GoRunKind::Package,
            target: ".".to_string(),
            program_args: Vec::new(),
            go_tool_args: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GoTestKind {
    #[default]
    Package,
    Directory,
    File,
    Function,
}

impl GoTestKind {
    pub const ALL: &'static [Self] = &[Self::Package, Self::Directory, Self::File, Self::Function];

    pub fn label(self) -> &'static str {
        match self {
            Self::Package => "Package",
            Self::Directory => "Directory",
            Self::File => "File",
            Self::Function => "Function",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoTestConfig {
    pub test_kind: GoTestKind,
    pub target: String,
    pub pattern: String,
    pub extra_args: Vec<String>,
}

impl Default for GoTestConfig {
    fn default() -> Self {
        Self {
            test_kind: GoTestKind::Package,
            target: "./...".to_string(),
            pattern: String::new(),
            extra_args: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CargoCommand {
    #[default]
    Run,
    Test,
    Build,
    Check,
    Custom(String),
}

impl CargoCommand {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Run => "run",
            Self::Test => "test",
            Self::Build => "build",
            Self::Check => "check",
            Self::Custom(value) => value.as_str(),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Run => "run",
            Self::Test => "test",
            Self::Build => "build",
            Self::Check => "check",
            Self::Custom(_) => "custom",
        }
    }

    pub fn from_subcommand(subcommand: &str) -> Self {
        match subcommand {
            "run" => Self::Run,
            "test" => Self::Test,
            "build" => Self::Build,
            "check" => Self::Check,
            other => Self::Custom(other.to_string()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CargoConfig {
    pub subcommand: CargoCommand,
    pub arguments: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShellScriptMode {
    #[default]
    Text,
    File,
}

impl ShellScriptMode {
    pub const ALL: &'static [Self] = &[Self::Text, Self::File];

    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "Script text",
            Self::File => "Script path",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellScriptConfig {
    pub mode: ShellScriptMode,
    pub script: String,
    pub interpreter: String,
    pub arguments: Vec<String>,
}

impl Default for ShellScriptConfig {
    fn default() -> Self {
        let interpreter = std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        Self {
            mode: ShellScriptMode::Text,
            script: String::new(),
            interpreter,
            arguments: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NpmConfig {
    pub script: String,
    pub arguments: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugConfig {
    pub adapter: String,
    pub request_summary: String,
    pub raw_scenario: Option<DebugScenario>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GenericConfig {
    pub command: String,
    pub arguments: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunConfigurationKind {
    GoBuild(GoBuildConfig),
    GoTest(GoTestConfig),
    Cargo(CargoConfig),
    ShellScript(ShellScriptConfig),
    Npm(NpmConfig),
    Debug(DebugConfig),
    Generic(GenericConfig),
}

impl RunConfigurationKind {
    pub fn config_type(&self) -> RunConfigurationType {
        match self {
            Self::GoBuild(_) => RunConfigurationType::GoBuild,
            Self::GoTest(_) => RunConfigurationType::GoTest,
            Self::Cargo(_) => RunConfigurationType::Cargo,
            Self::ShellScript(_) => RunConfigurationType::ShellScript,
            Self::Npm(_) => RunConfigurationType::Npm,
            Self::Debug(_) => RunConfigurationType::Debug,
            Self::Generic(_) => RunConfigurationType::Generic,
        }
    }

    pub fn from_template(template: &TaskTemplate) -> Self {
        let command = template.command.trim();
        let command_name = executable_basename(command);
        let args = &template.args;

        if command_name == "go" {
            if let Some(subcommand) = args.first() {
                if subcommand == "run" {
                    return Self::GoBuild(parse_go_build_args(&args[1..]));
                }
                if subcommand == "test" {
                    return Self::GoTest(parse_go_test_args(&args[1..]));
                }
            }
        }

        if command_name == "cargo" {
            let (subcommand, rest) = match args.first() {
                Some(first) => (CargoCommand::from_subcommand(first), args[1..].to_vec()),
                None => (CargoCommand::Custom(String::new()), Vec::new()),
            };
            return Self::Cargo(CargoConfig {
                subcommand,
                arguments: rest,
            });
        }

        if command_name == "npm" && args.first().map(String::as_str) == Some("run") {
            let script = args.get(1).cloned().unwrap_or_default();
            let rest = if args.len() > 2 {
                if args[2] == "--" {
                    args[3..].to_vec()
                } else {
                    args[2..].to_vec()
                }
            } else {
                Vec::new()
            };
            return Self::Npm(NpmConfig {
                script,
                arguments: rest,
            });
        }

        if is_shell_interpreter(command_name) {
            if let Some(first) = args.first() {
                if first == "-c" && args.len() >= 2 {
                    return Self::ShellScript(ShellScriptConfig {
                        mode: ShellScriptMode::Text,
                        script: args[1].clone(),
                        interpreter: command.to_string(),
                        arguments: args[2..].to_vec(),
                    });
                }
                if !first.starts_with('-') {
                    return Self::ShellScript(ShellScriptConfig {
                        mode: ShellScriptMode::File,
                        script: first.clone(),
                        interpreter: command.to_string(),
                        arguments: args[1..].to_vec(),
                    });
                }
            }
        }

        Self::Generic(GenericConfig {
            command: template.command.clone(),
            arguments: template.args.clone(),
        })
    }

    pub fn to_command_and_args(&self) -> (String, Vec<String>) {
        match self {
            Self::GoBuild(config) => {
                let mut args = vec!["run".to_string()];
                args.extend(config.go_tool_args.iter().cloned());
                if !config.target.trim().is_empty() {
                    args.push(config.target.trim().to_string());
                }
                args.extend(config.program_args.iter().cloned());
                ("go".to_string(), args)
            }
            Self::GoTest(config) => {
                let mut args = vec!["test".to_string()];
                if !config.pattern.trim().is_empty() {
                    args.push("-run".to_string());
                    args.push(config.pattern.trim().to_string());
                }
                args.extend(config.extra_args.iter().cloned());
                if !config.target.trim().is_empty() {
                    args.push(config.target.trim().to_string());
                }
                ("go".to_string(), args)
            }
            Self::Cargo(config) => {
                let mut args = Vec::new();
                let subcommand = config.subcommand.as_str().trim();
                if !subcommand.is_empty() {
                    args.push(subcommand.to_string());
                }
                args.extend(config.arguments.iter().cloned());
                ("cargo".to_string(), args)
            }
            Self::ShellScript(config) => {
                let interpreter = if config.interpreter.trim().is_empty() {
                    "/bin/sh".to_string()
                } else {
                    config.interpreter.trim().to_string()
                };
                let mut args = Vec::new();
                match config.mode {
                    ShellScriptMode::Text => {
                        args.push("-c".to_string());
                        args.push(config.script.clone());
                        args.extend(config.arguments.iter().cloned());
                    }
                    ShellScriptMode::File => {
                        if !config.script.trim().is_empty() {
                            args.push(config.script.trim().to_string());
                        }
                        args.extend(config.arguments.iter().cloned());
                    }
                }
                (interpreter, args)
            }
            Self::Npm(config) => {
                let mut args = vec!["run".to_string()];
                if !config.script.trim().is_empty() {
                    args.push(config.script.trim().to_string());
                }
                if !config.arguments.is_empty() {
                    if config.arguments.first().map(String::as_str) != Some("--") {
                        args.push("--".to_string());
                    }
                    args.extend(config.arguments.iter().cloned());
                }
                ("npm".to_string(), args)
            }
            Self::Debug(_) => (String::new(), Vec::new()),
            Self::Generic(config) => (config.command.trim().to_string(), config.arguments.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunConfiguration {
    pub id: usize,
    pub name: String,
    pub kind: RunConfigurationKind,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub env_files: Vec<String>,
    pub input_file: Option<String>,
    pub before_launch: Vec<BeforeLaunchTask>,
    pub allow_concurrent_runs: bool,
    pub scope: ConfigurationScope,
    pub source_path: Option<PathBuf>,
    pub original_index: Option<usize>,
    pub original_template: Option<TaskTemplate>,
}

impl RunConfiguration {
    pub fn new(id: usize, config_type: RunConfigurationType, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            kind: config_type.default_kind(),
            cwd: None,
            env: Vec::new(),
            env_files: Vec::new(),
            input_file: None,
            before_launch: Vec::new(),
            allow_concurrent_runs: false,
            scope: ConfigurationScope::Project,
            source_path: None,
            original_index: None,
            original_template: None,
        }
    }

    pub fn from_template(
        id: usize,
        template: TaskTemplate,
        scope: ConfigurationScope,
        source_path: Option<PathBuf>,
        original_index: Option<usize>,
    ) -> Self {
        let mut env: Vec<(String, String)> = template
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        env.sort_by(|a, b| a.0.cmp(&b.0));

        let kind = RunConfigurationKind::from_template(&template);
        Self {
            id,
            name: template.label.clone(),
            kind,
            cwd: template.cwd.clone(),
            env,
            env_files: template.env_files.clone(),
            input_file: template.input_file.clone(),
            before_launch: template.before_launch.clone(),
            allow_concurrent_runs: template.allow_concurrent_runs,
            scope,
            source_path,
            original_index,
            original_template: Some(template),
        }
    }

    pub fn from_debug_scenario(
        id: usize,
        scenario: DebugScenario,
        scope: ConfigurationScope,
        source_path: Option<PathBuf>,
        original_index: Option<usize>,
    ) -> Self {
        let request_summary = summarize_debug_scenario(&scenario);
        let cwd = scenario
            .config
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned);
        Self {
            id,
            name: scenario.label.to_string(),
            kind: RunConfigurationKind::Debug(DebugConfig {
                adapter: scenario.adapter.to_string(),
                request_summary,
                raw_scenario: Some(scenario),
            }),
            cwd,
            env: Vec::new(),
            env_files: Vec::new(),
            input_file: None,
            before_launch: Vec::new(),
            allow_concurrent_runs: false,
            scope,
            source_path,
            original_index,
            original_template: None,
        }
    }

    pub fn config_type(&self) -> RunConfigurationType {
        self.kind.config_type()
    }

    pub fn to_template(&self) -> Option<TaskTemplate> {
        if self.config_type().is_debug() {
            return None;
        }
        let (command, args) = self.kind.to_command_and_args();
        let env: HashMap<String, String> = self
            .env
            .iter()
            .filter(|(key, _)| !key.trim().is_empty())
            .map(|(key, value)| (key.trim().to_string(), value.clone()))
            .collect();
        let cwd = self
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let mut template = self.original_template.clone().unwrap_or_default();
        template.label = self.name.trim().to_string();
        template.command = command;
        template.args = args;
        template.cwd = cwd;
        template.env = env;
        template.env_files = self.env_files.clone();
        template.input_file = self.input_file.clone();
        template.before_launch = self.before_launch.clone();
        template.allow_concurrent_runs = self.allow_concurrent_runs;
        Some(template)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationField {
    Name,
    Command,
    Target,
    Script,
    Subcommand,
    EnvKey(usize),
    BeforeLaunch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationError {
    pub field: ValidationField,
    pub message: String,
}

impl ValidationError {
    fn new(field: ValidationField, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

pub fn validate_configuration(
    config: &RunConfiguration,
    all_configs: &[RunConfiguration],
) -> Vec<ValidationError> {
    if config.config_type().is_debug() {
        return Vec::new();
    }

    let mut errors = Vec::new();
    let trimmed_name = config.name.trim();
    if trimmed_name.is_empty() {
        errors.push(ValidationError::new(
            ValidationField::Name,
            "Name cannot be empty",
        ));
    } else if all_configs
        .iter()
        .any(|other| other.id != config.id && other.name.trim() == trimmed_name)
    {
        errors.push(ValidationError::new(
            ValidationField::Name,
            format!("A configuration named \"{trimmed_name}\" already exists"),
        ));
    }

    match &config.kind {
        RunConfigurationKind::GoBuild(go) => {
            if go.target.trim().is_empty() {
                errors.push(ValidationError::new(
                    ValidationField::Target,
                    "Target package or file is required",
                ));
            }
        }
        RunConfigurationKind::GoTest(go_test) => {
            if go_test.target.trim().is_empty() && go_test.pattern.trim().is_empty() {
                errors.push(ValidationError::new(
                    ValidationField::Target,
                    "Target or test pattern is required",
                ));
            }
        }
        RunConfigurationKind::Cargo(cargo) => {
            if cargo.subcommand.as_str().trim().is_empty() {
                errors.push(ValidationError::new(
                    ValidationField::Subcommand,
                    "Cargo command is required",
                ));
            }
        }
        RunConfigurationKind::ShellScript(shell) => {
            if shell.interpreter.trim().is_empty() {
                errors.push(ValidationError::new(
                    ValidationField::Command,
                    "Interpreter is required",
                ));
            }
            if shell.script.trim().is_empty() {
                errors.push(ValidationError::new(
                    ValidationField::Script,
                    match shell.mode {
                        ShellScriptMode::Text => "Script text is required",
                        ShellScriptMode::File => "Script path is required",
                    },
                ));
            }
        }
        RunConfigurationKind::Npm(npm) => {
            if npm.script.trim().is_empty() {
                errors.push(ValidationError::new(
                    ValidationField::Script,
                    "Script name is required",
                ));
            }
        }
        RunConfigurationKind::Generic(generic) => {
            if generic.command.trim().is_empty() {
                errors.push(ValidationError::new(
                    ValidationField::Command,
                    "Command is required",
                ));
            }
        }
        RunConfigurationKind::Debug(_) => {}
    }

    for (index, (key, _)) in config.env.iter().enumerate() {
        if key.trim().is_empty() {
            errors.push(ValidationError::new(
                ValidationField::EnvKey(index),
                "Environment variable name cannot be empty",
            ));
        }
    }

    if config
        .before_launch
        .iter()
        .any(|step| matches!(step, BeforeLaunchTask::Command(command) if command.trim().is_empty()))
    {
        errors.push(ValidationError::new(
            ValidationField::BeforeLaunch,
            "The shell command to run before launch is required",
        ));
    }

    errors
}

pub fn validate_configurations(
    configs: &[RunConfiguration],
) -> HashMap<usize, Vec<ValidationError>> {
    let mut all_errors = HashMap::default();
    for config in configs {
        let errors = validate_configuration(config, configs);
        if !errors.is_empty() {
            all_errors.insert(config.id, errors);
        }
    }
    all_errors
}

pub fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => match ch {
                '"' => quote = None,
                '\\' => match chars.peek().copied() {
                    Some(next @ ('"' | '\\' | '$' | '`')) => {
                        chars.next();
                        current.push(next);
                    }
                    _ => current.push(ch),
                },
                _ => current.push(ch),
            },
            Some(_) => current.push(ch),
            None => match ch {
                c if c.is_whitespace() => {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                '\\' => {
                    in_token = true;
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                _ => {
                    in_token = true;
                    current.push(ch);
                }
            },
        }
    }

    if in_token {
        args.push(current);
    }

    args
}

pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    let needs_quoting = arg
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\'' | '\\'));
    if !needs_quoting {
        return arg.to_string();
    }
    let mut escaped = String::with_capacity(arg.len() + 2);
    escaped.push('"');
    for ch in arg.chars() {
        match ch {
            '"' | '\\' | '$' | '`' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped.push('"');
    escaped
}

fn executable_basename(command: &str) -> &str {
    command.rsplit(['/', '\\']).next().unwrap_or(command)
}

fn is_shell_interpreter(basename: &str) -> bool {
    matches!(
        basename,
        "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "ash"
    )
}

fn go_build_flag_takes_value(flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    matches!(
        flag,
        "-C" | "-asmflags"
            | "-buildmode"
            | "-buildvcs"
            | "-compiler"
            | "-covermode"
            | "-coverpkg"
            | "-exec"
            | "-gccgoflags"
            | "-gcflags"
            | "-installsuffix"
            | "-ldflags"
            | "-mod"
            | "-modfile"
            | "-o"
            | "-overlay"
            | "-p"
            | "-pgo"
            | "-pkgdir"
            | "-tags"
            | "-toolexec"
    )
}

fn go_test_flag_takes_value(flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    go_build_flag_takes_value(flag)
        || matches!(
            flag,
            "-bench"
                | "-benchtime"
                | "-blockprofile"
                | "-blockprofilerate"
                | "-count"
                | "-coverprofile"
                | "-cpu"
                | "-cpuprofile"
                | "-fuzz"
                | "-fuzzminimizetime"
                | "-fuzztime"
                | "-list"
                | "-memprofile"
                | "-memprofilerate"
                | "-mutexprofile"
                | "-mutexprofilefraction"
                | "-outputdir"
                | "-parallel"
                | "-run"
                | "-shuffle"
                | "-skip"
                | "-timeout"
                | "-trace"
        )
}

fn parse_go_build_args(args: &[String]) -> GoBuildConfig {
    let mut go_tool_args = Vec::new();
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            index += 1;
            break;
        }
        if arg.starts_with('-') && arg != "-" {
            go_tool_args.push(arg.clone());
            index += 1;
            if go_build_flag_takes_value(arg) && index < args.len() {
                go_tool_args.push(args[index].clone());
                index += 1;
            }
        } else {
            break;
        }
    }

    let target = args.get(index).cloned().unwrap_or_default();
    let program_args = if index + 1 < args.len() {
        args[index + 1..].to_vec()
    } else {
        Vec::new()
    };

    let run_kind = if target.ends_with(".go") {
        GoRunKind::File
    } else if target == "." || target == ".." || target.ends_with('/') {
        GoRunKind::Directory
    } else {
        GoRunKind::Package
    };

    GoBuildConfig {
        run_kind,
        target,
        program_args,
        go_tool_args,
    }
}

fn parse_go_test_args(args: &[String]) -> GoTestConfig {
    let mut pattern = String::new();
    let mut extra_args = Vec::new();
    let mut targets = Vec::new();
    let mut index = 0;

    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            extra_args.extend(args[index..].iter().cloned());
            break;
        }
        if arg == "-run" {
            if let Some(value) = args.get(index + 1) {
                pattern = value.clone();
                index += 2;
                continue;
            }
            extra_args.push(arg.clone());
            index += 1;
            continue;
        }
        if let Some(value) = arg.strip_prefix("-run=") {
            pattern = value.to_string();
            index += 1;
            continue;
        }
        if arg.starts_with('-') && arg != "-" {
            extra_args.push(arg.clone());
            index += 1;
            if go_test_flag_takes_value(arg) && index < args.len() {
                extra_args.push(args[index].clone());
                index += 1;
            }
        } else {
            targets.push(arg.clone());
            index += 1;
        }
    }

    let target = targets.pop().unwrap_or_default();
    extra_args.extend(targets);

    let test_kind = if !pattern.is_empty() {
        GoTestKind::Function
    } else if target.ends_with(".go") {
        GoTestKind::File
    } else if target == "." || target == ".." || target.ends_with('/') {
        GoTestKind::Directory
    } else {
        GoTestKind::Package
    };

    GoTestConfig {
        test_kind,
        target,
        pattern,
        extra_args,
    }
}

fn summarize_debug_scenario(scenario: &DebugScenario) -> String {
    let request = scenario
        .config
        .get("request")
        .and_then(serde_json::Value::as_str);
    let program = scenario
        .config
        .get("program")
        .and_then(serde_json::Value::as_str);
    match (request, program) {
        (Some(req), Some(prog)) => format!("{req} {prog}"),
        (Some(req), None) => req.to_string(),
        (None, Some(prog)) => prog.to_string(),
        (None, None) => "debug scenario".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn template(command: &str, args: &[&str]) -> TaskTemplate {
        TaskTemplate {
            label: "test-label".to_string(),
            command: command.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn round_trip_go_build() {
        let mut tpl = template(
            "go",
            &[
                "run",
                "-race",
                "-tags",
                "dev",
                "./cmd/server",
                "--port",
                "8080",
            ],
        );
        tpl.cwd = Some("backend".to_string());
        tpl.allow_concurrent_runs = true;
        tpl.env.insert("CGO_ENABLED".to_string(), "1".to_string());
        tpl.env.insert("GOENV".to_string(), "off".to_string());
        tpl.env_files = vec![".env".to_string()];
        tpl.input_file = Some("input.txt".to_string());
        tpl.before_launch = vec![BeforeLaunchTask::Run("Build".to_string())];

        let config = RunConfiguration::from_template(
            1,
            tpl.clone(),
            ConfigurationScope::Project,
            None,
            Some(0),
        );
        assert_eq!(config.config_type(), RunConfigurationType::GoBuild);
        assert_eq!(
            config.kind,
            RunConfigurationKind::GoBuild(GoBuildConfig {
                run_kind: GoRunKind::Package,
                target: "./cmd/server".to_string(),
                program_args: vec!["--port".to_string(), "8080".to_string()],
                go_tool_args: vec!["-race".to_string(), "-tags".to_string(), "dev".to_string()],
            })
        );
        assert_eq!(config.to_template(), Some(tpl));
    }

    #[test]
    fn round_trip_go_build_file_and_dir() {
        let file_cfg = RunConfiguration::from_template(
            1,
            template("go", &["run", "main.go", "arg1"]),
            ConfigurationScope::Project,
            None,
            None,
        );
        assert_eq!(
            file_cfg.kind,
            RunConfigurationKind::GoBuild(GoBuildConfig {
                run_kind: GoRunKind::File,
                target: "main.go".to_string(),
                program_args: vec!["arg1".to_string()],
                go_tool_args: vec![],
            })
        );

        let dir_cfg = RunConfiguration::from_template(
            2,
            template("go", &["run", "./cmd/app/"]),
            ConfigurationScope::Global,
            None,
            None,
        );
        assert_eq!(
            dir_cfg.kind,
            RunConfigurationKind::GoBuild(GoBuildConfig {
                run_kind: GoRunKind::Directory,
                target: "./cmd/app/".to_string(),
                program_args: vec![],
                go_tool_args: vec![],
            })
        );
    }

    #[test]
    fn round_trip_go_test() {
        let tpl = template(
            "go",
            &["test", "-run", "^TestFoo$", "-v", "-count=1", "./pkg/..."],
        );
        let config = RunConfiguration::from_template(
            1,
            tpl.clone(),
            ConfigurationScope::Project,
            None,
            None,
        );
        assert_eq!(
            config.kind,
            RunConfigurationKind::GoTest(GoTestConfig {
                test_kind: GoTestKind::Function,
                target: "./pkg/...".to_string(),
                pattern: "^TestFoo$".to_string(),
                extra_args: vec!["-v".to_string(), "-count=1".to_string()],
            })
        );
        assert_eq!(config.to_template(), Some(tpl));
    }

    #[test]
    fn round_trip_go_test_equals_pattern() {
        let tpl = template("go", &["test", "-run=TestBar", "./..."]);
        let config =
            RunConfiguration::from_template(1, tpl, ConfigurationScope::Project, None, None);
        assert_eq!(
            config.kind,
            RunConfigurationKind::GoTest(GoTestConfig {
                test_kind: GoTestKind::Function,
                target: "./...".to_string(),
                pattern: "TestBar".to_string(),
                extra_args: vec![],
            })
        );
        let saved = config.to_template().expect("task template");
        assert_eq!(saved.args, vec!["test", "-run", "TestBar", "./..."]);
    }

    #[test]
    fn round_trip_cargo_known_and_custom() {
        for (subcommand, expected) in [
            ("run", CargoCommand::Run),
            ("test", CargoCommand::Test),
            ("build", CargoCommand::Build),
            ("check", CargoCommand::Check),
            ("clippy", CargoCommand::Custom("clippy".to_string())),
        ] {
            let tpl = template("cargo", &[subcommand, "--all-targets"]);
            let config = RunConfiguration::from_template(
                1,
                tpl.clone(),
                ConfigurationScope::Project,
                None,
                None,
            );
            assert_eq!(
                config.kind,
                RunConfigurationKind::Cargo(CargoConfig {
                    subcommand: expected,
                    arguments: vec!["--all-targets".to_string()],
                })
            );
            assert_eq!(config.to_template(), Some(tpl));
        }
    }

    #[test]
    fn round_trip_shell_script_text_and_file() {
        let text_tpl = template("/bin/bash", &["-c", "echo hello world"]);
        let text_cfg = RunConfiguration::from_template(
            1,
            text_tpl.clone(),
            ConfigurationScope::Project,
            None,
            None,
        );
        assert_eq!(
            text_cfg.kind,
            RunConfigurationKind::ShellScript(ShellScriptConfig {
                mode: ShellScriptMode::Text,
                script: "echo hello world".to_string(),
                interpreter: "/bin/bash".to_string(),
                arguments: vec![],
            })
        );
        assert_eq!(text_cfg.to_template(), Some(text_tpl));

        let file_tpl = template("sh", &["./scripts/deploy.sh", "--env", "staging"]);
        let file_cfg = RunConfiguration::from_template(
            2,
            file_tpl.clone(),
            ConfigurationScope::Project,
            None,
            None,
        );
        assert_eq!(
            file_cfg.kind,
            RunConfigurationKind::ShellScript(ShellScriptConfig {
                mode: ShellScriptMode::File,
                script: "./scripts/deploy.sh".to_string(),
                interpreter: "sh".to_string(),
                arguments: vec!["--env".to_string(), "staging".to_string()],
            })
        );
        assert_eq!(file_cfg.to_template(), Some(file_tpl));
    }

    #[test]
    fn round_trip_npm() {
        let tpl = template("npm", &["run", "dev", "--", "--port", "3000"]);
        let cfg = RunConfiguration::from_template(
            1,
            tpl.clone(),
            ConfigurationScope::Project,
            None,
            None,
        );
        assert_eq!(
            cfg.kind,
            RunConfigurationKind::Npm(NpmConfig {
                script: "dev".to_string(),
                arguments: vec!["--port".to_string(), "3000".to_string()],
            })
        );
        assert_eq!(cfg.to_template(), Some(tpl));
    }

    #[test]
    fn unknown_template_maps_to_generic_and_preserves_extra_fields() {
        let mut tpl = template("make", &["-j4", "all"]);
        tpl.use_new_terminal = true;
        tpl.show_summary = false;
        tpl.tags = vec!["build".to_string()];

        let cfg = RunConfiguration::from_template(
            1,
            tpl.clone(),
            ConfigurationScope::Project,
            None,
            None,
        );
        assert_eq!(cfg.config_type(), RunConfigurationType::Generic);
        assert_eq!(
            cfg.kind,
            RunConfigurationKind::Generic(GenericConfig {
                command: "make".to_string(),
                arguments: vec!["-j4".to_string(), "all".to_string()],
            })
        );
        assert_eq!(cfg.to_template(), Some(tpl));
    }

    #[test]
    fn split_and_join_args_quoting() {
        let args = vec![
            "--flag".to_string(),
            "hello world".to_string(),
            "it's".to_string(),
            "a\"b".to_string(),
            "".to_string(),
        ];
        let joined = join_args(&args);
        assert_eq!(split_args(&joined), args);
        assert_eq!(
            split_args("  'single quoted' \"double \\\"quoted\\\"\" plain\\ space "),
            vec!["single quoted", "double \"quoted\"", "plain space"]
        );
    }

    #[test]
    fn validation_catches_empty_duplicate_and_missing_command() {
        let empty = RunConfiguration::new(1, RunConfigurationType::Generic, "  ");
        let a = RunConfiguration {
            name: "dup".to_string(),
            kind: RunConfigurationKind::Generic(GenericConfig {
                command: "echo".to_string(),
                arguments: vec![],
            }),
            ..RunConfiguration::new(2, RunConfigurationType::Generic, "dup")
        };
        let b = RunConfiguration {
            name: "dup".to_string(),
            kind: RunConfigurationKind::Generic(GenericConfig {
                command: "ls".to_string(),
                arguments: vec![],
            }),
            ..RunConfiguration::new(3, RunConfigurationType::Generic, "dup")
        };
        let errors = validate_configurations(&[empty, a, b]);
        assert!(
            errors[&1]
                .iter()
                .any(|e| matches!(e.field, ValidationField::Name))
        );
        assert!(
            errors[&1]
                .iter()
                .any(|e| matches!(e.field, ValidationField::Command))
        );
        assert!(
            errors[&2]
                .iter()
                .any(|e| matches!(e.field, ValidationField::Name) && e.message.contains("already"))
        );
        assert!(
            errors[&3]
                .iter()
                .any(|e| matches!(e.field, ValidationField::Name) && e.message.contains("already"))
        );
    }
}

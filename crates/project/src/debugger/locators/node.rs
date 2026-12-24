use std::borrow::Cow;

use anyhow::{Result, bail};
use async_trait::async_trait;
use dap::{DapLocator, DebugRequest, adapters::DebugAdapterName};
use gpui::{BackgroundExecutor, SharedString};

use task::{DebugScenario, SpawnInTerminal, TaskTemplate, VariableName};

pub(crate) struct NodeLocator;

const TYPESCRIPT_RUNNER_VARIABLE: VariableName =
    VariableName::Custom(Cow::Borrowed("TYPESCRIPT_RUNNER"));

#[async_trait]
impl DapLocator for NodeLocator {
    fn name(&self) -> SharedString {
        SharedString::new_static("Node")
    }

    /// Determines whether this locator can generate debug target for given task.
    async fn create_scenario(
        &self,
        build_config: &TaskTemplate,
        resolved_label: &str,
        adapter: &DebugAdapterName,
    ) -> Option<DebugScenario> {
        if adapter.0.as_ref() != "JavaScript" {
            return None;
        }
        if build_config.command != TYPESCRIPT_RUNNER_VARIABLE.template_value()
            && build_config.command != "npm"
            && build_config.command != "pnpm"
            && build_config.command != "yarn"
            && build_config.command != "bun"
        {
            return None;
        }

        // `bun x` starts the binary with Node.js: Bun itself would stop at its own inspector.
        let runtime_args: &[&str] = if build_config.args.first().is_some_and(|arg| arg == "x") {
            &[]
        } else {
            &["--inspect-brk"]
        };
        let config = serde_json::json!({
            "request": "launch",
            "type": "pwa-node",
            "args": build_config.args.clone(),
            "cwd": build_config.cwd.clone(),
            "runtimeExecutable": build_config.command.clone(),
            "env": build_config.env.clone(),
            "runtimeArgs": runtime_args,
            "console": "integratedTerminal",
        });

        Some(DebugScenario {
            adapter: adapter.0.clone(),
            label: resolved_label.to_string().into(),
            build: None,
            config,
            tcp_connection: None,
            launched_task: None,
        })
    }

    async fn run(&self, _: SpawnInTerminal, _executor: BackgroundExecutor) -> Result<DebugRequest> {
        bail!("JavaScript locator should not require DapLocator::run to be ran");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debugs_test_runners_started_by_each_package_manager() {
        let adapter = DebugAdapterName("JavaScript".into());
        for (command, args, runtime_args) in [
            ("npm", vec!["exec", "--", "jest"], vec!["--inspect-brk"]),
            ("pnpm", vec!["exec", "--", "vitest"], vec!["--inspect-brk"]),
            ("yarn", vec!["exec", "--", "jest"], vec!["--inspect-brk"]),
            ("bun", vec!["x", "jest"], vec![]),
        ] {
            let template = TaskTemplate {
                command: command.to_string(),
                args: args.iter().map(|arg| arg.to_string()).collect(),
                ..Default::default()
            };
            let scenario = smol::block_on(NodeLocator.create_scenario(&template, "test", &adapter))
                .expect("a package manager's task can be debugged");
            assert_eq!(scenario.config["args"], serde_json::json!(args));
            assert_eq!(
                scenario.config["runtimeArgs"],
                serde_json::json!(runtime_args)
            );
        }
    }
}

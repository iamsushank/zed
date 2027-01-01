#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "windows")]
mod appx;

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    if let Err(error) = windows_impl::run(std::env::args_os().skip(1)) {
        log::error!("Failed to change the Explorer extension: {error:#}");
        eprintln!("Failed to change the Explorer extension: {error:#}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(target_os = "windows"))]
fn main() {}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::{ffi::OsString, path::Path};

    use crate::appx;
    use anyhow::{Context as _, Result, ensure};

    pub(crate) fn run(mut arguments: impl Iterator<Item = OsString>) -> Result<()> {
        let action = arguments
            .next()
            .as_deref()
            .and_then(|argument| argument.to_str())
            .and_then(appx::Action::parse)
            .context("Expected an Explorer extension command")?;
        ensure!(
            arguments.next().is_none(),
            "Explorer extension commands take no arguments"
        );

        let executable = std::env::current_exe()?;
        let helper_dir = executable.parent().context("No parent directory")?;
        if let Err(error) = init_log(helper_dir) {
            eprintln!("Could not open the log for Explorer integration: {error:#}");
        }
        action.run(helper_dir.parent().context("No parent directory")?)
    }

    fn init_log(helper_dir: &Path) -> Result<()> {
        simplelog::WriteLogger::init(
            simplelog::LevelFilter::Info,
            simplelog::Config::default(),
            std::fs::File::options()
                .append(true)
                .create(true)
                .open(helper_dir.join("auto_update_helper.log"))?,
        )?;
        Ok(())
    }
}

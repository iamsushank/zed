use ui::{Color, Icon, IconName, IconSize};

use crate::model::RunConfigurationType;

/// Returns the icon matching a run configuration type.
pub fn config_type_icon(config_type: RunConfigurationType, size: IconSize) -> Icon {
    match config_type {
        RunConfigurationType::GoBuild => Icon::from_path("icons/file_icons/go.svg")
            .size(size)
            .color(Color::Accent),
        RunConfigurationType::GoTest => Icon::from_path("icons/file_icons/go.svg")
            .size(size)
            .color(Color::Success),
        RunConfigurationType::Cargo => Icon::from_path("icons/file_icons/rust.svg")
            .size(size)
            .color(Color::Warning),
        RunConfigurationType::ShellScript => Icon::new(IconName::Terminal)
            .size(size)
            .color(Color::Muted),
        RunConfigurationType::Npm => Icon::from_path("icons/file_icons/package.svg")
            .size(size)
            .color(Color::Error),
        RunConfigurationType::Debug => Icon::new(IconName::Debug)
            .size(size)
            .color(Color::Success),
        RunConfigurationType::Generic => Icon::new(IconName::Terminal)
            .size(size)
            .color(Color::Muted),
    }
}

/// Returns the icon for a run configuration, refining generic entries by command name.
pub fn config_icon(
    config_type: RunConfigurationType,
    command: Option<&str>,
    size: IconSize,
) -> Icon {
    if config_type == RunConfigurationType::Generic {
        if let Some(command) = command {
            let executable = std::path::Path::new(command.trim())
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(command.trim());
            match executable {
                "go" | "go.exe" => {
                    return Icon::from_path("icons/file_icons/go.svg")
                        .size(size)
                        .color(Color::Muted);
                }
                "cargo" | "cargo.exe" | "rustc" | "rustc.exe" => {
                    return Icon::from_path("icons/file_icons/rust.svg")
                        .size(size)
                        .color(Color::Muted);
                }
                "npm" | "npm.cmd" | "node" | "node.exe" | "pnpm" | "yarn" | "bun" | "deno" => {
                    return Icon::from_path("icons/file_icons/package.svg")
                        .size(size)
                        .color(Color::Muted);
                }
                _ => {}
            }
        }
    }
    config_type_icon(config_type, size)
}

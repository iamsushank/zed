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
        RunConfigurationType::Generic => Icon::new(IconName::PlayOutlined)
            .size(size)
            .color(Color::Muted),
    }
}

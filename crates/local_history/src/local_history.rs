mod recorder;
mod store;

pub use recorder::*;
pub use store::*;

use settings::{RegisterSetting, Settings};

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub struct LocalHistorySettings {
    pub enabled: bool,
    pub limits: Limits,
}

impl Settings for LocalHistorySettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let content = content.local_history.clone().unwrap_or_default();
        let defaults = Limits::default();
        let megabytes = |value: Option<u64>, max: u64, default: u64| {
            value.map_or(default, |value| value.clamp(16, max) * 1024 * 1024)
        };
        Self {
            enabled: content.enabled.unwrap_or(true),
            limits: Limits {
                working_days: content
                    .working_days
                    .unwrap_or(defaults.working_days)
                    .clamp(1, 365),
                project_bytes: megabytes(
                    content.max_project_size_mb,
                    16 * 1024,
                    defaults.project_bytes,
                ),
                total_bytes: megabytes(
                    content.max_total_size_mb,
                    1024 * 1024,
                    defaults.total_bytes,
                ),
            },
        }
    }
}

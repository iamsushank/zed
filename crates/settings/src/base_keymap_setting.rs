use std::fmt::{Display, Formatter};

use crate::{self as settings, settings_content::BaseKeymapContent};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{RegisterSetting, Settings};

/// Base key bindings scheme. Base keymaps can be overridden with user keymaps.
///
/// Default: JetBrains
#[derive(
    Copy, Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default, RegisterSetting,
)]
pub enum BaseKeymap {
    #[default]
    JetBrains,
    IntelliJClassic,
    VSCode,
    Eclipse,
    NetBeans,
    VisualStudio,
    ReSharper,
    None,
}

impl From<BaseKeymapContent> for BaseKeymap {
    fn from(value: BaseKeymapContent) -> Self {
        match value {
            BaseKeymapContent::JetBrains => Self::JetBrains,
            BaseKeymapContent::IntelliJClassic => Self::IntelliJClassic,
            BaseKeymapContent::VSCode => Self::VSCode,
            BaseKeymapContent::Eclipse => Self::Eclipse,
            BaseKeymapContent::NetBeans => Self::NetBeans,
            BaseKeymapContent::VisualStudio => Self::VisualStudio,
            BaseKeymapContent::ReSharper => Self::ReSharper,
            BaseKeymapContent::None => Self::None,
        }
    }
}
impl Into<BaseKeymapContent> for BaseKeymap {
    fn into(self) -> BaseKeymapContent {
        match self {
            BaseKeymap::JetBrains => BaseKeymapContent::JetBrains,
            BaseKeymap::IntelliJClassic => BaseKeymapContent::IntelliJClassic,
            BaseKeymap::VSCode => BaseKeymapContent::VSCode,
            BaseKeymap::Eclipse => BaseKeymapContent::Eclipse,
            BaseKeymap::NetBeans => BaseKeymapContent::NetBeans,
            BaseKeymap::VisualStudio => BaseKeymapContent::VisualStudio,
            BaseKeymap::ReSharper => BaseKeymapContent::ReSharper,
            BaseKeymap::None => BaseKeymapContent::None,
        }
    }
}

impl Display for BaseKeymap {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            BaseKeymap::JetBrains => write!(f, "JetBrains"),
            BaseKeymap::IntelliJClassic => write!(f, "IntelliJ IDEA Classic"),
            BaseKeymap::VSCode => write!(f, "VS Code"),
            BaseKeymap::Eclipse => write!(f, "Eclipse"),
            BaseKeymap::NetBeans => write!(f, "NetBeans"),
            BaseKeymap::VisualStudio => write!(f, "Visual Studio"),
            BaseKeymap::ReSharper => write!(f, "ReSharper"),
            BaseKeymap::None => write!(f, "None"),
        }
    }
}

impl BaseKeymap {
    #[cfg(target_os = "macos")]
    pub const OPTIONS: [(&'static str, Self); 7] = [
        ("macOS", Self::JetBrains),
        ("IntelliJ IDEA Classic", Self::IntelliJClassic),
        ("VS Code", Self::VSCode),
        ("Eclipse", Self::Eclipse),
        ("NetBeans", Self::NetBeans),
        ("Visual Studio", Self::VisualStudio),
        ("ReSharper", Self::ReSharper),
    ];

    // "IntelliJ IDEA Classic" is a macOS key map only.
    #[cfg(not(target_os = "macos"))]
    pub const OPTIONS: [(&'static str, Self); 6] = [
        ("Windows", Self::JetBrains),
        ("VS Code", Self::VSCode),
        ("Eclipse", Self::Eclipse),
        ("NetBeans", Self::NetBeans),
        ("Visual Studio", Self::VisualStudio),
        ("ReSharper", Self::ReSharper),
    ];

    pub fn asset_path(&self) -> Option<&'static str> {
        #[cfg(target_os = "macos")]
        match self {
            BaseKeymap::JetBrains => Some("keymaps/macos/jetbrains.json"),
            BaseKeymap::IntelliJClassic => Some("keymaps/macos/intellij_classic.json"),
            BaseKeymap::VSCode => Some("keymaps/macos/vscode.json"),
            BaseKeymap::Eclipse => Some("keymaps/macos/eclipse.json"),
            BaseKeymap::NetBeans => Some("keymaps/macos/netbeans.json"),
            BaseKeymap::VisualStudio => Some("keymaps/macos/visual_studio.json"),
            BaseKeymap::ReSharper => Some("keymaps/macos/resharper.json"),
            BaseKeymap::None => None,
        }

        #[cfg(not(target_os = "macos"))]
        match self {
            BaseKeymap::JetBrains | BaseKeymap::IntelliJClassic => {
                Some("keymaps/linux/jetbrains.json")
            }
            BaseKeymap::VSCode => Some("keymaps/linux/vscode.json"),
            BaseKeymap::Eclipse => Some("keymaps/linux/eclipse.json"),
            BaseKeymap::NetBeans => Some("keymaps/linux/netbeans.json"),
            BaseKeymap::VisualStudio => Some("keymaps/linux/visual_studio.json"),
            BaseKeymap::ReSharper => Some("keymaps/linux/resharper.json"),
            BaseKeymap::None => None,
        }
    }

    pub fn names() -> impl Iterator<Item = &'static str> {
        Self::OPTIONS.iter().map(|(name, _)| *name)
    }

    pub fn from_names(option: &str) -> BaseKeymap {
        Self::OPTIONS
            .iter()
            .copied()
            .find_map(|(name, value)| (name == option).then_some(value))
            .unwrap_or_default()
    }
}

impl Settings for BaseKeymap {
    fn from_settings(s: &crate::settings_content::SettingsContent) -> Self {
        s.base_keymap.unwrap().into()
    }
}

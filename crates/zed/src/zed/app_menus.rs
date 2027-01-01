use gpui::{App, Menu, MenuItem, OsAction};
use project::DisableAiSettings;
use release_channel::ReleaseChannel;
use settings::Settings;
use util::ResultExt as _;
use zed_actions::{
    Quit,
    action_table::{self, MenuEntry, NativeItem},
    dev,
};

pub fn app_menus(cx: &mut App) -> Vec<Menu> {
    let app_name = ReleaseChannel::try_global(cx)
        .map(|channel| channel.display_name())
        .unwrap_or_else(|| release_channel::RELEASE_CHANNEL.display_name());

    let mut menus = vec![Menu {
        name: app_name.into(),
        disabled: false,
        items: vec![
            MenuItem::action(format!("About {app_name}"), zed_actions::About),
            MenuItem::separator(),
            #[cfg(not(target_os = "windows"))]
            MenuItem::action("Install CLI", install_cli::InstallCliBinary),
            MenuItem::separator(),
            MenuItem::action("Settings…", zed_actions::OpenSettings),
            MenuItem::separator(),
            #[cfg(target_os = "macos")]
            MenuItem::os_submenu("Services", gpui::SystemMenuType::Services),
            MenuItem::separator(),
            #[cfg(target_os = "macos")]
            MenuItem::action(format!("Hide {app_name}"), super::Hide),
            #[cfg(target_os = "macos")]
            MenuItem::action("Hide Others", super::HideOthers),
            #[cfg(target_os = "macos")]
            MenuItem::action("Show All", super::ShowAll),
            MenuItem::separator(),
            MenuItem::action(format!("Quit {app_name}"), Quit),
        ],
    }];

    let disable_ai = DisableAiSettings::get_global(cx).disable_ai;
    for &(name, entries) in action_table::MENUS {
        let mut items = menu_items(entries, disable_ai, cx);
        match name {
            "View"
                if cfg!(debug_assertions)
                    && ReleaseChannel::try_global(cx) == Some(ReleaseChannel::Dev) =>
            {
                items.push(MenuItem::separator());
                items.push(MenuItem::action(
                    "Toggle GPUI Inspector",
                    dev::ToggleInspector,
                ));
            }
            "Window" => {
                items.splice(
                    0..0,
                    [
                        MenuItem::action("Minimize", super::Minimize),
                        MenuItem::action("Zoom", super::Zoom),
                        MenuItem::separator(),
                    ],
                );
            }
            _ => {}
        }
        menus.push(Menu {
            name: name.into(),
            disabled: false,
            items,
        });
    }
    menus
}

fn menu_items(entries: &[MenuEntry], disable_ai: bool, cx: &App) -> Vec<MenuItem> {
    let mut items = Vec::new();
    for entry in entries {
        match entry {
            MenuEntry::Item(id, label) => {
                if !(disable_ai && id.starts_with("agents.")) {
                    items.extend(menu_item(id, label, None, cx));
                }
            }
            MenuEntry::Native(native) => {
                let (label, os_action) = match native {
                    NativeItem::Undo => ("Undo", OsAction::Undo),
                    NativeItem::Redo => ("Redo", OsAction::Redo),
                    NativeItem::Cut => ("Cut", OsAction::Cut),
                    NativeItem::Copy => ("Copy", OsAction::Copy),
                    NativeItem::Paste => ("Paste", OsAction::Paste),
                    NativeItem::SelectAll => ("Select All", OsAction::SelectAll),
                };
                items.extend(menu_item(native.id(), label, Some(os_action), cx));
            }
            MenuEntry::Submenu(name, entries) => {
                items.push(MenuItem::submenu(Menu {
                    name: (*name).into(),
                    disabled: false,
                    items: menu_items(entries, disable_ai, cx),
                }));
            }
            MenuEntry::Separator => items.push(MenuItem::separator()),
        }
    }
    // Leaving out the AI entries can leave separators with nothing between them.
    items.dedup_by(|next, previous| {
        matches!(next, MenuItem::Separator) && matches!(previous, MenuItem::Separator)
    });
    items
}

fn menu_item(id: &str, label: &str, os_action: Option<OsAction>, cx: &App) -> Option<MenuItem> {
    let entry = action_table::entry_for_id(id)?;
    let label = match id {
        "help.showLog" if cfg!(target_os = "windows") => "Show Log in Explorer",
        "help.showLog" if cfg!(not(target_os = "macos")) => "Show Log in Files",
        _ => label,
    };
    let arguments = entry
        .arguments
        .map(serde_json::from_str)
        .transpose()
        .log_err()?;
    let action = cx.build_action(entry.action, arguments).log_err()?;
    Some(MenuItem::Action {
        name: label.to_string().into(),
        action,
        os_action,
        checked: false,
        disabled: false,
    })
}

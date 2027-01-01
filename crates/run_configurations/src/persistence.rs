use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use collections::HashMap;
use fs::Fs;
use gpui::App;
use project::{Inventory, Project, TaskSourceKind, project_settings::project_file_in_use};
use serde_json::json;
use settings_json::{
    append_top_level_array_value_in_json_text, infer_json_indent_size, parse_json_with_comments,
    replace_top_level_array_value_in_json_text, to_pretty_json,
};
use task::TaskTemplate;
use util::rel_path::RelPath;

use crate::model::{ConfigurationScope, RunConfiguration};

/// Resolves the path of the project's `tasks.json` inside the first visible directory worktree.
pub fn project_tasks_file_path(project: &Project, cx: &App) -> Option<PathBuf> {
    project_file_path(project, paths::local_tasks_file_relative_paths(), cx)
}

/// Resolves the path of the project's `debug.json` inside the first visible directory worktree.
pub fn project_debug_file_path(project: &Project, cx: &App) -> Option<PathBuf> {
    project_file_path(project, paths::local_debug_file_relative_paths(), cx)
}

fn project_file_path(project: &Project, candidates: [&RelPath; 2], cx: &App) -> Option<PathBuf> {
    let worktree = project.visible_worktrees(cx).find(|worktree| {
        let worktree = worktree.read(cx);
        worktree.root_entry().is_some_and(|entry| entry.is_dir())
    })?;
    let worktree = worktree.read(cx);
    let path = project_file_in_use(worktree, RelPath::empty(), candidates);
    Some(worktree.abs_path().join(path.as_std_path()))
}

/// Returns the root directory of the first visible directory worktree.
pub fn project_root_dir(project: &Project, cx: &App) -> Option<PathBuf> {
    project
        .visible_worktrees(cx)
        .find_map(|worktree| worktree.read(cx).root_dir().map(|dir| dir.to_path_buf()))
}

/// Loads task templates and debug scenarios from the project's [`Inventory`]
/// into editable [`RunConfiguration`] entries, assigning sequential ids starting at 1.
pub fn load_from_inventory(
    inventory: &Inventory,
    project: &Project,
    cx: &App,
) -> Vec<RunConfiguration> {
    let worktree = project
        .visible_worktrees(cx)
        .find(|worktree| worktree.read(cx).root_entry().is_some_and(|e| e.is_dir()));
    let worktree_id = worktree.as_ref().map(|wt| wt.read(cx).id());

    let resolve_source =
        |source: &TaskSourceKind, file_name: &str| -> (ConfigurationScope, Option<PathBuf>) {
            match source {
                TaskSourceKind::Worktree {
                    id,
                    directory_in_worktree,
                    ..
                } => {
                    let path = project.worktree_for_id(*id, cx).map(|wt| {
                        wt.read(cx)
                            .abs_path()
                            .join(directory_in_worktree.as_std_path())
                            .join(file_name)
                    });
                    (ConfigurationScope::Project, path)
                }
                TaskSourceKind::AbsPath { abs_path, .. } => {
                    (ConfigurationScope::Global, Some(abs_path.clone()))
                }
                _ => (ConfigurationScope::Project, None),
            }
        };

    let mut next_id = 1usize;
    let mut configs = Vec::new();
    let mut per_file_index: HashMap<PathBuf, usize> = HashMap::default();

    for (source, template) in inventory.file_based_templates(worktree_id) {
        let (scope, path) = resolve_source(&source, paths::task_file_name());
        let index = path.as_ref().map(|path| {
            let entry = per_file_index.entry(path.clone()).or_insert(0);
            let idx = *entry;
            *entry += 1;
            idx
        });
        configs.push(RunConfiguration::from_template(
            next_id, template, scope, path, index,
        ));
        next_id += 1;
    }

    let mut per_debug_file_index: HashMap<PathBuf, usize> = HashMap::default();
    for (source, scenario) in inventory.file_based_debug_scenarios(worktree_id) {
        let (scope, path) = resolve_source(&source, paths::debug_task_file_name());
        let index = path.as_ref().map(|path| {
            let entry = per_debug_file_index.entry(path.clone()).or_insert(0);
            let idx = *entry;
            *entry += 1;
            idx
        });
        configs.push(RunConfiguration::from_debug_scenario(
            next_id, scenario, scope, path, index,
        ));
        next_id += 1;
    }

    configs
}

/// Persists changes between `original` and `updated` configurations back to the
/// appropriate project (`tasks.json`) or global (`paths::tasks_file()`) files
/// through `fs`, preserving JSONC comments and untouched entries.
pub async fn save_configurations(
    fs: &dyn Fs,
    project_tasks_path: Option<&Path>,
    global_tasks_path: &Path,
    original: &[RunConfiguration],
    updated: &[RunConfiguration],
) -> Result<()> {
    let target_path = |config: &RunConfiguration| -> Result<PathBuf> {
        match config.scope {
            ConfigurationScope::Project => {
                if let Some(path) = &config.source_path {
                    return Ok(path.clone());
                }
                project_tasks_path
                    .map(Path::to_path_buf)
                    .context("No project directory is open to store .oneide/tasks.json")
            }
            ConfigurationScope::Global => {
                if let Some(path) = &config.source_path {
                    return Ok(path.clone());
                }
                Ok(global_tasks_path.to_path_buf())
            }
        }
    };

    let original_tasks: HashMap<usize, &RunConfiguration> = original
        .iter()
        .filter(|config| !config.config_type().is_debug())
        .map(|config| (config.id, config))
        .collect();

    let updated_tasks: Vec<&RunConfiguration> = updated
        .iter()
        .filter(|config| !config.config_type().is_debug())
        .collect();

    let mut original_by_file: HashMap<PathBuf, Vec<&RunConfiguration>> = HashMap::default();
    let mut updated_by_file: HashMap<PathBuf, Vec<&RunConfiguration>> = HashMap::default();
    let mut touched_files: Vec<PathBuf> = Vec::new();

    let push_touched = |files: &mut Vec<PathBuf>, path: &Path| {
        if !files.iter().any(|existing| existing == path) {
            files.push(path.to_path_buf());
        }
    };

    for config in original_tasks.values() {
        let path = target_path(config)?;
        original_by_file
            .entry(path.clone())
            .or_default()
            .push(config);
        push_touched(&mut touched_files, &path);
    }

    for config in &updated_tasks {
        let path = match config.scope {
            ConfigurationScope::Project => project_tasks_path
                .map(Path::to_path_buf)
                .or_else(|| config.source_path.clone())
                .context("No project directory is open to store .oneide/tasks.json")?,
            ConfigurationScope::Global => global_tasks_path.to_path_buf(),
        };
        updated_by_file
            .entry(path.clone())
            .or_default()
            .push(config);
        push_touched(&mut touched_files, &path);
    }

    for file_path in touched_files {
        let orig_list = original_by_file.remove(&file_path).unwrap_or_default();
        let next_list = updated_by_file.remove(&file_path).unwrap_or_default();

        if !file_has_changes(&orig_list, &next_list) {
            continue;
        }

        let existing_text = match fs.load(&file_path).await {
            Ok(text) => Some(text),
            Err(_) if !fs.is_file(&file_path).await => None,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Failed to read {}", file_path.display()));
            }
        };

        let new_text = apply_file_changes(existing_text.as_deref(), &orig_list, &next_list)?;

        if let Some(parent) = file_path.parent() {
            fs.create_dir(parent)
                .await
                .with_context(|| format!("Failed to create directory {}", parent.display()))?;
        }
        fs.atomic_write(file_path.clone(), new_text)
            .await
            .with_context(|| format!("Failed to write {}", file_path.display()))?;
    }

    Ok(())
}

/// Reads the `"scripts"` keys from `<root>/package.json` through `fs`.
/// Returns an empty list if the file is missing or cannot be parsed.
pub async fn load_npm_scripts(fs: &dyn Fs, root: &Path) -> Vec<String> {
    let package_json_path = root.join("package.json");
    let Ok(content) = fs.load(&package_json_path).await else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
        return Vec::new();
    };
    let mut scripts: Vec<String> = value
        .get("scripts")
        .and_then(serde_json::Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    scripts.sort();
    scripts
}

fn file_has_changes(original: &[&RunConfiguration], updated: &[&RunConfiguration]) -> bool {
    if original.len() != updated.len() {
        return true;
    }
    let mut orig_sorted: Vec<&RunConfiguration> = original.to_vec();
    orig_sorted.sort_by_key(|c| c.original_index.unwrap_or(usize::MAX));
    for (orig, next) in orig_sorted.iter().zip(updated.iter()) {
        if orig.id != next.id {
            return true;
        }
        if orig.to_template() != next.to_template() {
            return true;
        }
    }
    false
}

/// Applies removals, updates, reordering, and additions to a `tasks.json` JSONC string.
pub fn apply_file_changes(
    existing_text: Option<&str>,
    original: &[&RunConfiguration],
    updated: &[&RunConfiguration],
) -> Result<String> {
    let Some(existing_text) = existing_text else {
        let objects: Vec<serde_json::Value> = updated
            .iter()
            .filter_map(|config| config.to_template())
            .map(|template| minimal_template_value(&template))
            .collect();
        let array = serde_json::Value::Array(objects);
        let mut rendered = to_pretty_json(&array, 2, 0);
        rendered.push('\n');
        return Ok(rendered);
    };

    if existing_text.trim().is_empty() {
        let objects: Vec<serde_json::Value> = updated
            .iter()
            .filter_map(|config| config.to_template())
            .map(|template| minimal_template_value(&template))
            .collect();
        let array = serde_json::Value::Array(objects);
        let mut rendered = to_pretty_json(&array, 2, 0);
        rendered.push('\n');
        return Ok(rendered);
    }

    let tab_size = infer_json_indent_size(existing_text);
    let parsed_entries: Vec<serde_json::Value> =
        parse_json_with_comments::<Vec<serde_json::Value>>(existing_text)
            .context("Failed to parse existing tasks.json as a JSON array")?;

    let mut text = existing_text.to_string();
    let updated_by_id: HashMap<usize, &RunConfiguration> =
        updated.iter().map(|c| (c.id, *c)).collect();

    // Map each original entry to its actual index in the JSON array.
    let mut orig_indices: HashMap<usize, usize> = HashMap::default();
    for orig in original {
        let expected_label = orig.original_template.as_ref().map(|t| t.label.as_str());
        let resolved_index = find_entry_index(&parsed_entries, orig.original_index, expected_label);
        if let Some(index) = resolved_index {
            orig_indices.insert(orig.id, index);
        }
    }

    // Track surviving original entries in their original file order.
    let mut surviving_orig: Vec<(usize, usize)> = original
        .iter()
        .filter(|orig| updated_by_id.contains_key(&orig.id))
        .filter_map(|orig| orig_indices.get(&orig.id).map(|&idx| (orig.id, idx)))
        .collect();
    surviving_orig.sort_by_key(|(_, idx)| *idx);

    let surviving_next_ids: Vec<usize> = updated
        .iter()
        .filter(|next| orig_indices.contains_key(&next.id))
        .map(|next| next.id)
        .collect();

    let order_changed = surviving_orig
        .iter()
        .map(|(id, _)| *id)
        .ne(surviving_next_ids.iter().copied());

    // 1. Apply in-place field updates or reordered object replacements.
    if order_changed && surviving_orig.len() == surviving_next_ids.len() {
        let mut slot_replacements: Vec<(usize, serde_json::Value)> = Vec::new();
        for (&(_, slot_index), &next_id) in surviving_orig.iter().zip(surviving_next_ids.iter()) {
            let next_config = updated_by_id[&next_id];
            let next_template = next_config
                .to_template()
                .context("Cannot serialize debug scenario to tasks.json")?;
            let orig_index = orig_indices[&next_id];
            let mut merged = parsed_entries
                .get(orig_index)
                .cloned()
                .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
            apply_template_fields_to_value(&mut merged, &next_template);
            slot_replacements.push((slot_index, merged));
        }
        // Replace from highest index to lowest so byte ranges remain valid.
        slot_replacements.sort_by_key(|(idx, _)| std::cmp::Reverse(*idx));
        for (slot_index, value) in slot_replacements {
            let (range, replacement) = replace_top_level_array_value_in_json_text(
                &text,
                &[] as &[&str],
                Some(&value),
                None,
                slot_index,
                tab_size,
            );
            text.replace_range(range, &replacement);
        }
    } else {
        // Update individual changed fields inside surviving entries in reverse index order.
        let mut updates: Vec<(usize, &RunConfiguration, &RunConfiguration)> = surviving_orig
            .iter()
            .filter_map(|(id, index)| {
                let orig = original.iter().find(|c| c.id == *id)?;
                let next = updated_by_id.get(id)?;
                if orig.to_template() != next.to_template() {
                    Some((*index, *orig, *next))
                } else {
                    None
                }
            })
            .collect();
        updates.sort_by_key(|(idx, _, _)| std::cmp::Reverse(*idx));

        for (index, orig, next) in updates {
            let Some(orig_tpl) = orig.original_template.as_ref() else {
                continue;
            };
            let Some(next_tpl) = next.to_template() else {
                continue;
            };
            text = update_entry_fields(&text, index, orig_tpl, &next_tpl, tab_size);
        }
    }

    // 2. Remove deleted entries from highest index to lowest.
    let mut removed_indices: Vec<usize> = original
        .iter()
        .filter(|orig| !updated_by_id.contains_key(&orig.id))
        .filter_map(|orig| orig_indices.get(&orig.id).copied())
        .collect();
    removed_indices.sort_by(|a, b| b.cmp(a));
    removed_indices.dedup();
    for index in removed_indices {
        let (range, replacement) = replace_top_level_array_value_in_json_text(
            &text,
            &[] as &[&str],
            None,
            None,
            index,
            tab_size,
        );
        text.replace_range(range, &replacement);
    }

    // 3. Append newly added entries (or entries moved into this file from another scope).
    for next in updated {
        if orig_indices.contains_key(&next.id) {
            continue;
        }
        let Some(template) = next.to_template() else {
            continue;
        };
        let value = minimal_template_value(&template);
        let (range, replacement) =
            append_top_level_array_value_in_json_text(&text, &value, tab_size);
        text.replace_range(range, &replacement);
    }

    Ok(text)
}

fn find_entry_index(
    entries: &[serde_json::Value],
    hint: Option<usize>,
    expected_label: Option<&str>,
) -> Option<usize> {
    if let Some(index) = hint {
        if let Some(entry) = entries.get(index) {
            if expected_label.is_none()
                || entry.get("label").and_then(serde_json::Value::as_str) == expected_label
            {
                return Some(index);
            }
        }
    }
    let label = expected_label?;
    entries
        .iter()
        .position(|entry| entry.get("label").and_then(serde_json::Value::as_str) == Some(label))
}

fn update_entry_fields(
    initial_text: &str,
    entry_index: usize,
    orig: &TaskTemplate,
    next: &TaskTemplate,
    tab_size: usize,
) -> String {
    let mut text = initial_text.to_string();

    if orig.label != next.label {
        let value = serde_json::Value::String(next.label.clone());
        let (range, replacement) = replace_top_level_array_value_in_json_text(
            &text,
            &["label"],
            Some(&value),
            None,
            entry_index,
            tab_size,
        );
        text.replace_range(range, &replacement);
    }

    if orig.command != next.command {
        let value = serde_json::Value::String(next.command.clone());
        let (range, replacement) = replace_top_level_array_value_in_json_text(
            &text,
            &["command"],
            Some(&value),
            None,
            entry_index,
            tab_size,
        );
        text.replace_range(range, &replacement);
    }

    if orig.args != next.args {
        let new_val = if next.args.is_empty() {
            None
        } else {
            Some(serde_json::Value::Array(
                next.args
                    .iter()
                    .map(|arg| serde_json::Value::String(arg.clone()))
                    .collect(),
            ))
        };
        let (range, replacement) = replace_top_level_array_value_in_json_text(
            &text,
            &["args"],
            new_val.as_ref(),
            None,
            entry_index,
            tab_size,
        );
        text.replace_range(range, &replacement);
    }

    if orig.cwd != next.cwd {
        let new_val = next.cwd.clone().map(serde_json::Value::String);
        let (range, replacement) = replace_top_level_array_value_in_json_text(
            &text,
            &["cwd"],
            new_val.as_ref(),
            None,
            entry_index,
            tab_size,
        );
        text.replace_range(range, &replacement);
    }

    if orig.env != next.env {
        let new_val = if next.env.is_empty() {
            None
        } else {
            let mut entries: Vec<(&String, &String)> = next.env.iter().collect();
            entries.sort_by_key(|(k, _)| *k);
            let mut map = serde_json::Map::new();
            for (k, v) in entries {
                map.insert(k.clone(), serde_json::Value::String(v.clone()));
            }
            Some(serde_json::Value::Object(map))
        };
        let (range, replacement) = replace_top_level_array_value_in_json_text(
            &text,
            &["env"],
            new_val.as_ref(),
            None,
            entry_index,
            tab_size,
        );
        text.replace_range(range, &replacement);
    }

    if orig.allow_concurrent_runs != next.allow_concurrent_runs {
        let new_val = if next.allow_concurrent_runs {
            Some(serde_json::Value::Bool(true))
        } else {
            None
        };
        let (range, replacement) = replace_top_level_array_value_in_json_text(
            &text,
            &["allow_concurrent_runs"],
            new_val.as_ref(),
            None,
            entry_index,
            tab_size,
        );
        text.replace_range(range, &replacement);
    }

    for ((key, original), (_, value)) in launch_fields(orig).into_iter().zip(launch_fields(next)) {
        if original != value {
            let (range, replacement) = replace_top_level_array_value_in_json_text(
                &text,
                &[key],
                value.as_ref(),
                None,
                entry_index,
                tab_size,
            );
            text.replace_range(range, &replacement);
        }
    }

    text
}

/// The fields that say what happens before the command starts; `None` leaves a field out.
fn launch_fields(template: &TaskTemplate) -> [(&'static str, Option<serde_json::Value>); 3] {
    [
        (
            "env_files",
            (!template.env_files.is_empty()).then(|| json!(template.env_files)),
        ),
        (
            "input_file",
            template.input_file.as_ref().map(|path| json!(path)),
        ),
        (
            "before_launch",
            (!template.before_launch.is_empty()).then(|| json!(template.before_launch)),
        ),
    ]
}

fn apply_template_fields_to_value(target: &mut serde_json::Value, template: &TaskTemplate) {
    let Some(map) = target.as_object_mut() else {
        *target = minimal_template_value(template);
        return;
    };
    map.insert(
        "label".to_string(),
        serde_json::Value::String(template.label.clone()),
    );
    map.insert(
        "command".to_string(),
        serde_json::Value::String(template.command.clone()),
    );
    if template.args.is_empty() {
        map.remove("args");
    } else {
        map.insert(
            "args".to_string(),
            serde_json::Value::Array(
                template
                    .args
                    .iter()
                    .map(|arg| serde_json::Value::String(arg.clone()))
                    .collect(),
            ),
        );
    }
    if let Some(cwd) = &template.cwd {
        map.insert("cwd".to_string(), serde_json::Value::String(cwd.clone()));
    } else {
        map.remove("cwd");
    }
    if template.env.is_empty() {
        map.remove("env");
    } else {
        let mut entries: Vec<(&String, &String)> = template.env.iter().collect();
        entries.sort_by_key(|(k, _)| *k);
        let mut env_map = serde_json::Map::new();
        for (k, v) in entries {
            env_map.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
        map.insert("env".to_string(), serde_json::Value::Object(env_map));
    }
    if template.allow_concurrent_runs {
        map.insert(
            "allow_concurrent_runs".to_string(),
            serde_json::Value::Bool(true),
        );
    } else {
        map.remove("allow_concurrent_runs");
    }
    for (key, value) in launch_fields(template) {
        match value {
            Some(value) => map.insert(key.to_string(), value),
            None => map.remove(key),
        };
    }
}

fn minimal_template_value(template: &TaskTemplate) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert(
        "label".to_string(),
        serde_json::Value::String(template.label.clone()),
    );
    map.insert(
        "command".to_string(),
        serde_json::Value::String(template.command.clone()),
    );
    if !template.args.is_empty() {
        map.insert(
            "args".to_string(),
            serde_json::Value::Array(
                template
                    .args
                    .iter()
                    .map(|arg| serde_json::Value::String(arg.clone()))
                    .collect(),
            ),
        );
    }
    if let Some(cwd) = &template.cwd {
        map.insert("cwd".to_string(), serde_json::Value::String(cwd.clone()));
    }
    if !template.env.is_empty() {
        let mut entries: Vec<(&String, &String)> = template.env.iter().collect();
        entries.sort_by_key(|(k, _)| *k);
        let mut env_map = serde_json::Map::new();
        for (k, v) in entries {
            env_map.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
        map.insert("env".to_string(), serde_json::Value::Object(env_map));
    }
    if template.allow_concurrent_runs {
        map.insert(
            "allow_concurrent_runs".to_string(),
            serde_json::Value::Bool(true),
        );
    }
    for (key, value) in launch_fields(template) {
        if let Some(value) = value {
            map.insert(key.to_string(), value);
        }
    }
    if !template.tags.is_empty() {
        map.insert(
            "tags".to_string(),
            serde_json::Value::Array(
                template
                    .tags
                    .iter()
                    .map(|tag| serde_json::Value::String(tag.clone()))
                    .collect(),
            ),
        );
    }
    serde_json::Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CargoCommand, CargoConfig, GenericConfig, RunConfigurationKind};
    use fs::FakeFs;
    use gpui::TestAppContext;
    use pretty_assertions::assert_eq;
    use task::BeforeLaunchTask;

    fn parse_tasks(text: &str) -> Vec<TaskTemplate> {
        parse_json_with_comments(text).expect("valid tasks.json")
    }

    #[gpui::test]
    async fn save_preserves_comments_and_untouched_entries(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let project_tasks = PathBuf::from("/project/.zed/tasks.json");
        let global_tasks = PathBuf::from("/config/tasks.json");
        let initial = r#"[
  // Keep this comment about the first task
  {
    "label": "Build",
    "command": "cargo",
    "args": ["build"]
  },
  {
    // Untouched task comment
    "label": "Untouched",
    "command": "make",
    "args": ["all"]
  }
]
"#;
        fs.insert_tree(
            "/project",
            serde_json::json!({
                ".zed": {
                    "tasks.json": initial
                }
            }),
        )
        .await;

        let templates = parse_tasks(initial);
        let original = vec![
            RunConfiguration::from_template(
                1,
                templates[0].clone(),
                ConfigurationScope::Project,
                Some(project_tasks.clone()),
                Some(0),
            ),
            RunConfiguration::from_template(
                2,
                templates[1].clone(),
                ConfigurationScope::Project,
                Some(project_tasks.clone()),
                Some(1),
            ),
        ];

        let mut updated = original.clone();
        updated[0].name = "Build Release".to_string();
        updated[0].kind = RunConfigurationKind::Cargo(CargoConfig {
            subcommand: CargoCommand::Build,
            arguments: vec!["--release".to_string()],
        });

        save_configurations(
            fs.as_ref(),
            Some(&project_tasks),
            &global_tasks,
            &original,
            &updated,
        )
        .await
        .expect("save succeeds");

        let saved = fs.load(&project_tasks).await.expect("file exists");
        assert!(saved.contains("// Keep this comment about the first task"));
        assert!(saved.contains("// Untouched task comment"));

        let parsed = parse_tasks(&saved);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].label, "Build Release");
        assert_eq!(parsed[0].args, vec!["build", "--release"]);
        assert_eq!(parsed[1], templates[1]);
    }

    #[gpui::test]
    async fn preparation_is_written_only_where_it_was_changed(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let project_tasks = PathBuf::from("/project/.zed/tasks.json");
        let global_tasks = PathBuf::from("/config/tasks.json");
        let other = r#"  {
    // Untouched
    "label": "Other",   "command": "make",
    "env_files": [ "a.env" ],
  }"#;
        let initial = format!(
            "[\n  {{\n    // Mine\n    \"label\": \"App\",\n    \"command\": \"app\"\n  }},\n{other}\n]\n"
        );
        fs.insert_tree(
            "/project",
            serde_json::json!({ ".zed": { "tasks.json": initial } }),
        )
        .await;
        let load = |text: &str| {
            parse_tasks(text)
                .into_iter()
                .enumerate()
                .map(|(index, template)| {
                    RunConfiguration::from_template(
                        index,
                        template,
                        ConfigurationScope::Project,
                        Some(project_tasks.clone()),
                        Some(index),
                    )
                })
                .collect::<Vec<_>>()
        };
        let original = load(&initial);

        let mut updated = original.clone();
        updated[0].env_files = vec![".env".into(), "local.env".into()];
        updated[0].input_file = Some("in.txt".into());
        updated[0].before_launch = vec![BeforeLaunchTask::Run("Other".into())];
        save_configurations(
            fs.as_ref(),
            Some(&project_tasks),
            &global_tasks,
            &original,
            &updated,
        )
        .await
        .unwrap();
        let saved = fs.load(&project_tasks).await.unwrap();
        assert!(saved.contains("// Mine"));
        assert!(saved.contains(other), "{saved}");
        let template = &parse_tasks(&saved)[0];
        assert_eq!(template.env_files, [".env", "local.env"]);
        assert_eq!(template.input_file.as_deref(), Some("in.txt"));
        assert_eq!(
            template.before_launch,
            [BeforeLaunchTask::Run("Other".into())]
        );

        let original = load(&saved);
        let mut updated = original.clone();
        updated[0].env_files.clear();
        updated[0].input_file = None;
        updated[0].before_launch.clear();
        save_configurations(
            fs.as_ref(),
            Some(&project_tasks),
            &global_tasks,
            &original,
            &updated,
        )
        .await
        .unwrap();
        let saved = fs.load(&project_tasks).await.unwrap();
        assert!(!saved.contains("input_file") && !saved.contains("before_launch"));
        assert!(!parse_tasks(&saved)[0].needs_preparation());
        assert!(saved.contains(other));
    }

    #[gpui::test]
    async fn save_creates_missing_project_tasks_file(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/project", serde_json::json!({})).await;
        let project_tasks = PathBuf::from("/project/.zed/tasks.json");
        let global_tasks = PathBuf::from("/config/tasks.json");

        let mut cfg = RunConfiguration::new(1, crate::RunConfigurationType::Cargo, "Run App");
        cfg.kind = RunConfigurationKind::Cargo(CargoConfig {
            subcommand: CargoCommand::Run,
            arguments: vec!["--bin".to_string(), "app".to_string()],
        });
        cfg.scope = ConfigurationScope::Project;

        save_configurations(
            fs.as_ref(),
            Some(&project_tasks),
            &global_tasks,
            &[],
            &[cfg],
        )
        .await
        .expect("save creates file");

        let saved = fs.load(&project_tasks).await.expect("tasks.json created");
        let parsed = parse_tasks(&saved);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].label, "Run App");
        assert_eq!(parsed[0].command, "cargo");
        assert_eq!(parsed[0].args, vec!["run", "--bin", "app"]);
    }

    #[gpui::test]
    async fn save_moves_configuration_between_project_and_global(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let project_tasks = PathBuf::from("/project/.zed/tasks.json");
        let global_tasks = PathBuf::from("/config/tasks.json");
        fs.insert_tree(
            "/project",
            serde_json::json!({
                ".zed": {
                    "tasks.json": r#"[{"label": "Shared", "command": "echo", "args": ["hi"]}]"#
                }
            }),
        )
        .await;
        fs.insert_tree("/config", serde_json::json!({})).await;

        let initial_tpl = TaskTemplate {
            label: "Shared".to_string(),
            command: "echo".to_string(),
            args: vec!["hi".to_string()],
            ..Default::default()
        };
        let original = vec![RunConfiguration::from_template(
            1,
            initial_tpl,
            ConfigurationScope::Project,
            Some(project_tasks.clone()),
            Some(0),
        )];
        let mut updated = original.clone();
        updated[0].scope = ConfigurationScope::Global;

        save_configurations(
            fs.as_ref(),
            Some(&project_tasks),
            &global_tasks,
            &original,
            &updated,
        )
        .await
        .expect("save moves task");

        let project_saved = fs.load(&project_tasks).await.expect("project file exists");
        let global_saved = fs.load(&global_tasks).await.expect("global file created");
        assert!(parse_tasks(&project_saved).is_empty());
        let global_parsed = parse_tasks(&global_saved);
        assert_eq!(global_parsed.len(), 1);
        assert_eq!(global_parsed[0].label, "Shared");
    }

    #[gpui::test]
    async fn save_reorders_entries_preserving_between_comments(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        let project_tasks = PathBuf::from("/project/.zed/tasks.json");
        let global_tasks = PathBuf::from("/config/tasks.json");
        let initial = r#"[
  // First slot comment
  {
    "label": "First",
    "command": "echo",
    "args": ["1"]
  },
  // Second slot comment
  {
    "label": "Second",
    "command": "echo",
    "args": ["2"]
  }
]
"#;
        fs.insert_tree(
            "/project",
            serde_json::json!({
                ".zed": {
                    "tasks.json": initial
                }
            }),
        )
        .await;

        let templates = parse_tasks(initial);
        let original = vec![
            RunConfiguration::from_template(
                1,
                templates[0].clone(),
                ConfigurationScope::Project,
                Some(project_tasks.clone()),
                Some(0),
            ),
            RunConfiguration::from_template(
                2,
                templates[1].clone(),
                ConfigurationScope::Project,
                Some(project_tasks.clone()),
                Some(1),
            ),
        ];
        let updated = vec![original[1].clone(), original[0].clone()];

        save_configurations(
            fs.as_ref(),
            Some(&project_tasks),
            &global_tasks,
            &original,
            &updated,
        )
        .await
        .expect("save reorders");

        let saved = fs.load(&project_tasks).await.expect("file exists");
        assert!(saved.contains("// First slot comment"));
        assert!(saved.contains("// Second slot comment"));
        let parsed = parse_tasks(&saved);
        assert_eq!(parsed[0].label, "Second");
        assert_eq!(parsed[1].label, "First");
    }

    #[gpui::test]
    async fn load_npm_scripts_reads_package_json(cx: &mut TestAppContext) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            "/web",
            serde_json::json!({
                "package.json": r#"{"name":"web","scripts":{"dev":"vite","build":"tsc"}}"#
            }),
        )
        .await;

        let scripts = load_npm_scripts(fs.as_ref(), Path::new("/web")).await;
        assert_eq!(scripts, vec!["build", "dev"]);
        assert!(
            load_npm_scripts(fs.as_ref(), Path::new("/missing"))
                .await
                .is_empty()
        );
    }

    #[test]
    fn generic_append_and_remove_in_jsonc() {
        let initial = "[\n  // keep\n  {\"label\": \"One\", \"command\": \"ls\"}\n]\n";
        let orig_one = RunConfiguration::from_template(
            1,
            TaskTemplate {
                label: "One".to_string(),
                command: "ls".to_string(),
                ..Default::default()
            },
            ConfigurationScope::Project,
            None,
            Some(0),
        );
        let new_two = RunConfiguration {
            kind: RunConfigurationKind::Generic(GenericConfig {
                command: "pwd".to_string(),
                arguments: vec![],
            }),
            ..RunConfiguration::new(2, crate::RunConfigurationType::Generic, "Two")
        };
        let after_append = apply_file_changes(Some(initial), &[&orig_one], &[&orig_one, &new_two])
            .expect("append succeeds");
        assert!(after_append.contains("// keep"));
        assert_eq!(parse_tasks(&after_append).len(), 2);

        let after_remove =
            apply_file_changes(Some(initial), &[&orig_one], &[]).expect("remove succeeds");
        assert!(after_remove.contains("// keep"));
        assert!(parse_tasks(&after_remove).is_empty());
    }
}

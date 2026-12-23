use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, bail};
use collections::IndexMap;
use fs::Fs;
use futures::{StreamExt as _, lock::Mutex};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Task, WeakEntity,
};
use serde::{Deserialize, Serialize};

use super::{
    FileTemplate, TemplateFragment, builtin_code_templates, builtin_file_templates,
    builtin_includes,
};
use crate::store::{read_file, write_file};

/// Which set of templates a project uses: the one shared by all projects, or its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateScheme {
    #[default]
    Default,
    Project,
}

/// What differs from the built-in templates.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileTemplateCustomizations {
    /// Added templates, and edited built-in ones under the id of the built-in template.
    pub templates: IndexMap<String, FileTemplate>,
    /// Ids of removed built-in templates.
    pub deleted: Vec<String>,
    /// Added and edited includes, by name.
    pub includes: IndexMap<String, TemplateFragment>,
    /// Names of removed built-in includes.
    pub deleted_includes: Vec<String>,
    /// Edited code template bodies, by name.
    pub code: IndexMap<String, String>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectFileTemplates {
    pub scheme: TemplateScheme,
    /// The project's own templates, once it has used the Project scheme.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub customizations: Option<FileTemplateCustomizations>,
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// The contents of the user's file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileTemplateFile {
    pub default: FileTemplateCustomizations,
    /// By the absolute path of the project's root.
    pub projects: IndexMap<String, ProjectFileTemplates>,
    /// Fields this version does not know, kept so that saving does not drop them.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl FileTemplateFile {
    fn scheme(&self, root: Option<&str>) -> TemplateScheme {
        root.and_then(|root| self.projects.get(root))
            .map(|project| project.scheme)
            .unwrap_or_default()
    }

    fn customizations(&self, root: Option<&str>) -> &FileTemplateCustomizations {
        root.and_then(|root| self.projects.get(root))
            .filter(|project| project.scheme == TemplateScheme::Project)
            .and_then(|project| project.customizations.as_ref())
            .unwrap_or(&self.default)
    }

    /// The customizations of a scheme, the project's starting as a copy of the default ones.
    fn customizations_mut(
        &mut self,
        root: Option<String>,
        scheme: TemplateScheme,
    ) -> &mut FileTemplateCustomizations {
        match (scheme, root) {
            (TemplateScheme::Project, Some(root)) => self
                .projects
                .entry(root)
                .or_default()
                .customizations
                .get_or_insert_with(|| self.default.clone()),
            _ => &mut self.default,
        }
    }
}

struct GlobalFileTemplateStore(Entity<FileTemplateStore>);

impl Global for GlobalFileTemplateStore {}

/// The file templates: the built-in ones with the user's changes applied. Observers are notified
/// when the templates, the schemes or the load error change.
pub struct FileTemplateStore {
    fs: Arc<dyn Fs>,
    path: PathBuf,
    builtins: Vec<FileTemplate>,
    builtin_includes: Vec<TemplateFragment>,
    builtin_code_templates: Vec<TemplateFragment>,
    file: FileTemplateFile,
    load_error: Option<SharedString>,
    /// Held from reading the file until its contents are applied, so that changes made at the same
    /// time are not lost and an older version of the file never replaces a newer one.
    file_access: Arc<Mutex<()>>,
    _watch_file: Task<()>,
}

pub(crate) fn init(fs: Arc<dyn Fs>, cx: &mut App) {
    let path = paths::config_dir().join("file_templates.json");
    let store = cx.new(|cx| FileTemplateStore::new(fs, path, cx));
    cx.set_global(GlobalFileTemplateStore(store));
}

impl FileTemplateStore {
    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalFileTemplateStore>()
            .map(|store| store.0.clone())
    }

    fn new(fs: Arc<dyn Fs>, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let watch_file = cx.spawn({
            let fs = fs.clone();
            let path = path.clone();
            async move |this, cx| Self::watch_file(this, fs, path, cx).await
        });
        Self {
            fs,
            path,
            builtins: builtin_file_templates(),
            builtin_includes: builtin_includes(),
            builtin_code_templates: builtin_code_templates(),
            file: FileTemplateFile::default(),
            load_error: None,
            file_access: Arc::default(),
            _watch_file: watch_file,
        }
    }

    async fn watch_file(this: WeakEntity<Self>, fs: Arc<dyn Fs>, path: PathBuf, cx: &mut AsyncApp) {
        let Some(directory) = path.parent() else {
            return;
        };
        // The directory rather than the file, which may not exist yet.
        let (mut events, _watcher) = fs.watch(directory, Duration::from_millis(100)).await;
        if Self::reload(&this, cx).await.is_err() {
            return;
        }
        while let Some(events) = events.next().await {
            let concerns_file = events
                .iter()
                .any(|event| event.path.file_name() == path.file_name() || event.path == directory);
            if concerns_file && Self::reload(&this, cx).await.is_err() {
                return;
            }
        }
    }

    /// Fails only when the store is gone.
    async fn reload(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (fs, path, file_access) = this.read_with(cx, |this, _| {
            (this.fs.clone(), this.path.clone(), this.file_access.clone())
        })?;
        let _guard = file_access.lock().await;
        let result = cx
            .background_spawn(async move { read_file(fs.as_ref(), &path).await })
            .await;
        this.update(cx, |this, cx| match result {
            Ok(file) => this.apply(file, cx),
            Err(error) => {
                let message = SharedString::from(format!("{error:#}"));
                log::error!("{message}");
                if this.load_error.as_ref() != Some(&message) {
                    this.load_error = Some(message);
                    cx.notify();
                }
            }
        })
    }

    fn apply(&mut self, file: FileTemplateFile, cx: &mut Context<Self>) {
        let recovered = self.load_error.take().is_some();
        if self.file != file {
            self.file = file;
            cx.notify();
        } else if recovered {
            cx.notify();
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Why the user's file could not be read. The templates are then those of the last version
    /// that could.
    pub fn load_error(&self) -> Option<&SharedString> {
        self.load_error.as_ref()
    }

    /// The scheme of the project at `root`.
    pub fn scheme(&self, root: Option<&str>) -> TemplateScheme {
        self.file.scheme(root)
    }

    /// The templates of the project's scheme, built-in ones first.
    pub fn templates(&self, root: Option<&str>) -> Vec<FileTemplate> {
        let customizations = self.file.customizations(root);
        let builtin = self
            .builtins
            .iter()
            .filter(|template| !customizations.deleted.contains(&template.id))
            .map(
                |template| match customizations.templates.get(&template.id) {
                    Some(edited) => FileTemplate {
                        id: template.id.clone(),
                        ..edited.clone()
                    },
                    None => template.clone(),
                },
            );
        let added = customizations
            .templates
            .iter()
            .filter(|(id, _)| !self.is_builtin_template(id) && !customizations.deleted.contains(id))
            .map(|(id, template)| FileTemplate {
                id: id.clone(),
                ..template.clone()
            });
        builtin.chain(added).collect()
    }

    pub fn template(&self, root: Option<&str>, id: &str) -> Option<FileTemplate> {
        self.templates(root)
            .into_iter()
            .find(|template| template.id == id)
    }

    pub fn includes(&self, root: Option<&str>) -> Vec<TemplateFragment> {
        let customizations = self.file.customizations(root);
        let builtin = self
            .builtin_includes
            .iter()
            .filter(|include| !customizations.deleted_includes.contains(&include.name))
            .map(|include| {
                customizations
                    .includes
                    .get(&include.name)
                    .unwrap_or(include)
                    .clone()
            });
        let added = customizations
            .includes
            .iter()
            .filter(|(name, _)| !self.is_builtin_include(name))
            .map(|(name, include)| TemplateFragment {
                name: name.clone(),
                ..include.clone()
            });
        builtin.chain(added).collect()
    }

    pub fn code_templates(&self, root: Option<&str>) -> Vec<TemplateFragment> {
        let customizations = self.file.customizations(root);
        self.builtin_code_templates
            .iter()
            .map(|template| TemplateFragment {
                body: customizations
                    .code
                    .get(&template.name)
                    .unwrap_or(&template.body)
                    .clone(),
                ..template.clone()
            })
            .collect()
    }

    pub fn is_builtin_template(&self, id: &str) -> bool {
        self.builtins.iter().any(|template| template.id == id)
    }

    pub fn is_modified_template(&self, root: Option<&str>, id: &str) -> bool {
        self.is_builtin_template(id) && self.file.customizations(root).templates.contains_key(id)
    }

    pub fn is_builtin_include(&self, name: &str) -> bool {
        self.builtin_includes
            .iter()
            .any(|include| include.name == name)
    }

    pub fn is_modified_include(&self, root: Option<&str>, name: &str) -> bool {
        self.is_builtin_include(name) && self.file.customizations(root).includes.contains_key(name)
    }

    pub fn is_modified_code_template(&self, root: Option<&str>, name: &str) -> bool {
        self.file.customizations(root).code.contains_key(name)
    }

    pub fn new_template_id() -> String {
        format!("user.{}", uuid::Uuid::new_v4())
    }

    pub fn new_kind_id() -> String {
        format!("kind.{}", uuid::Uuid::new_v4())
    }

    pub fn set_scheme(
        &mut self,
        root: String,
        scheme: TemplateScheme,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change_file(cx, move |file| {
            if scheme == TemplateScheme::Project {
                file.customizations_mut(Some(root.clone()), scheme);
            }
            file.projects.entry(root).or_default().scheme = scheme;
            Ok(())
        })
    }

    /// Adds a template, or replaces the one with the same id, in `scheme`, else in the scheme the
    /// project uses.
    pub fn save_template(
        &mut self,
        root: Option<String>,
        scheme: Option<TemplateScheme>,
        template: FileTemplate,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let is_unchanged_builtin = self.builtins.contains(&template);
        self.change_customizations(root, scheme, cx, move |customizations| {
            customizations.deleted.retain(|id| *id != template.id);
            if is_unchanged_builtin {
                customizations.templates.shift_remove(&template.id);
            } else {
                customizations
                    .templates
                    .insert(template.id.clone(), template);
            }
            Ok(())
        })
    }

    pub fn remove_template(
        &mut self,
        root: Option<String>,
        id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let is_builtin = self.is_builtin_template(&id);
        self.change_customizations(root, None, cx, move |customizations| {
            customizations.templates.shift_remove(&id);
            if is_builtin && !customizations.deleted.contains(&id) {
                customizations.deleted.push(id);
            }
            Ok(())
        })
    }

    /// Restores an edited or removed built-in template.
    pub fn reset_template(
        &mut self,
        root: Option<String>,
        id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if !self.is_builtin_template(&id) {
            return Task::ready(Err(anyhow::anyhow!("{id:?} is not a built-in template")));
        }
        self.change_customizations(root, None, cx, move |customizations| {
            customizations.templates.shift_remove(&id);
            customizations.deleted.retain(|deleted| *deleted != id);
            Ok(())
        })
    }

    /// Adds or changes an include. `previous_name` is the name it had, if it existed.
    pub fn save_include(
        &mut self,
        root: Option<String>,
        previous_name: Option<String>,
        include: TemplateFragment,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let is_renamed = previous_name.as_deref() != Some(include.name.as_str());
        if include.name.trim().is_empty() {
            return Task::ready(Err(anyhow::anyhow!("An include needs a name")));
        }
        if is_renamed
            && self
                .includes(root.as_deref())
                .iter()
                .any(|existing| existing.name == include.name)
        {
            return Task::ready(Err(anyhow::anyhow!(
                "An include named {:?} already exists",
                include.name
            )));
        }
        let previous_builtin = previous_name
            .as_deref()
            .is_some_and(|name| self.is_builtin_include(name));
        let is_unchanged_builtin = self
            .builtin_includes
            .iter()
            .any(|builtin| builtin.name == include.name && builtin.body == include.body);
        self.change_customizations(root, None, cx, move |customizations| {
            customizations
                .deleted_includes
                .retain(|name| *name != include.name);
            if is_renamed && let Some(previous_name) = previous_name {
                customizations.includes.shift_remove(&previous_name);
                if previous_builtin && !customizations.deleted_includes.contains(&previous_name) {
                    customizations.deleted_includes.push(previous_name);
                }
            }
            if is_unchanged_builtin {
                customizations.includes.shift_remove(&include.name);
            } else {
                customizations
                    .includes
                    .insert(include.name.clone(), include);
            }
            Ok(())
        })
    }

    pub fn remove_include(
        &mut self,
        root: Option<String>,
        name: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let is_builtin = self.is_builtin_include(&name);
        self.change_customizations(root, None, cx, move |customizations| {
            customizations.includes.shift_remove(&name);
            if is_builtin && !customizations.deleted_includes.contains(&name) {
                customizations.deleted_includes.push(name);
            }
            Ok(())
        })
    }

    pub fn reset_include(
        &mut self,
        root: Option<String>,
        name: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change_customizations(root, None, cx, move |customizations| {
            customizations.includes.shift_remove(&name);
            customizations
                .deleted_includes
                .retain(|deleted| *deleted != name);
            Ok(())
        })
    }

    /// Changes the body of a code template. The built-in body is not stored.
    pub fn save_code_template(
        &mut self,
        root: Option<String>,
        name: String,
        body: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let Some(builtin) = self
            .builtin_code_templates
            .iter()
            .find(|template| template.name == name)
        else {
            return Task::ready(Err(anyhow::anyhow!("no code template {name:?}")));
        };
        let is_builtin_body = builtin.body == body;
        self.change_customizations(root, None, cx, move |customizations| {
            if is_builtin_body {
                customizations.code.shift_remove(&name);
            } else {
                customizations.code.insert(name, body);
            }
            Ok(())
        })
    }

    pub fn reset_code_template(
        &mut self,
        root: Option<String>,
        name: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change_customizations(root, None, cx, move |customizations| {
            customizations.code.shift_remove(&name);
            Ok(())
        })
    }

    fn change_customizations(
        &mut self,
        root: Option<String>,
        scheme: Option<TemplateScheme>,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut FileTemplateCustomizations) -> Result<()> + Send + 'static,
    ) -> Task<Result<()>> {
        self.change_file(cx, move |file| {
            let scheme = scheme.unwrap_or_else(|| file.scheme(root.as_deref()));
            if scheme == TemplateScheme::Project && root.is_none() {
                bail!("There is no open project to keep templates for");
            }
            change(file.customizations_mut(root, scheme))
        })
    }

    /// Changes the file as it is on disk now. Fails without writing when it cannot be read, since
    /// that would lose whatever it contains.
    fn change_file(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut FileTemplateFile) -> Result<()> + Send + 'static,
    ) -> Task<Result<()>> {
        let fs = self.fs.clone();
        let path = self.path.clone();
        let file_access = self.file_access.clone();
        cx.spawn(async move |this, cx| {
            let _guard = file_access.lock().await;
            let file = cx
                .background_spawn(async move {
                    let mut file = read_file::<FileTemplateFile>(fs.as_ref(), &path).await?;
                    change(&mut file)?;
                    write_file(fs.as_ref(), path, &file).await?;
                    anyhow::Ok(file)
                })
                .await?;
            this.update(cx, |this, cx| this.apply(file, cx))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_templates::{FileTemplateKind, NameStyle};
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;

    const PATH: &str = "/config/file_templates.json";

    async fn store(
        contents: Option<&str>,
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<FileTemplateStore>) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/config", json!({})).await;
        if let Some(contents) = contents {
            fs.insert_file(PATH, contents.as_bytes().to_vec()).await;
        }
        let store = cx.new(|cx| FileTemplateStore::new(fs.clone(), PATH.into(), cx));
        cx.run_until_parked();
        (fs, store)
    }

    fn user_template(id: &str, name: &str) -> FileTemplate {
        FileTemplate {
            id: id.to_string(),
            name: name.to_string(),
            extension: "txt".to_string(),
            name_style: NameStyle::AsIs,
            kinds: vec![FileTemplateKind {
                id: "default".to_string(),
                label: "Default".to_string(),
                body: "body\n".to_string(),
                ..FileTemplateKind::default()
            }],
            ..FileTemplate::default()
        }
    }

    fn names(
        store: &Entity<FileTemplateStore>,
        root: Option<&str>,
        cx: &TestAppContext,
    ) -> Vec<String> {
        store.read_with(cx, |store, _| {
            store
                .templates(root)
                .into_iter()
                .map(|template| template.name)
                .collect()
        })
    }

    #[gpui::test]
    async fn test_edits_removals_and_resets_of_builtins(cx: &mut TestAppContext) {
        let (fs, store) = store(None, cx).await;
        let builtin_count = store.read_with(cx, |store, _| store.templates(None).len());
        assert_eq!(builtin_count, 31);

        let mut rust = store
            .read_with(cx, |store, _| store.template(None, "rust"))
            .unwrap();
        rust.name = "Rust Source".to_string();
        store
            .update(cx, |store, cx| store.save_template(None, None, rust, cx))
            .await
            .unwrap();
        store
            .update(cx, |store, cx| {
                store.remove_template(None, "go".to_string(), cx)
            })
            .await
            .unwrap();
        store
            .update(cx, |store, cx| {
                store.save_template(None, None, user_template("user.one", "Mine"), cx)
            })
            .await
            .unwrap();
        let listed = names(&store, None, cx);
        assert_eq!(listed.len(), builtin_count);
        assert!(listed.contains(&"Rust Source".to_string()));
        assert!(!listed.contains(&"Go File".to_string()));
        assert_eq!(listed.last().map(String::as_str), Some("Mine"));
        store.read_with(cx, |store, _| {
            assert!(store.is_modified_template(None, "rust"));
            assert!(!store.is_modified_template(None, "user.one"));
        });

        let written: serde_json::Value =
            serde_json::from_str(&fs.load(Path::new(PATH)).await.unwrap()).unwrap();
        assert_eq!(written["default"]["deleted"], json!(["go"]));

        for id in ["rust", "go"] {
            store
                .update(cx, |store, cx| {
                    store.reset_template(None, id.to_string(), cx)
                })
                .await
                .unwrap();
        }
        let listed = names(&store, None, cx);
        assert!(listed.contains(&"Rust File".to_string()));
        assert!(listed.contains(&"Go File".to_string()));
    }

    #[gpui::test]
    async fn test_project_scheme_is_a_copy_kept_per_project(cx: &mut TestAppContext) {
        let (_fs, store) = store(None, cx).await;
        store
            .update(cx, |store, cx| {
                store.save_template(None, None, user_template("user.default", "Shared"), cx)
            })
            .await
            .unwrap();
        store
            .update(cx, |store, cx| {
                store.set_scheme("/p".to_string(), TemplateScheme::Project, cx)
            })
            .await
            .unwrap();
        assert!(names(&store, Some("/p"), cx).contains(&"Shared".to_string()));

        let root = Some("/p".to_string());
        store
            .update(cx, |store, cx| {
                store.save_template(
                    root.clone(),
                    None,
                    user_template("user.project", "Only here"),
                    cx,
                )
            })
            .await
            .unwrap();
        store
            .update(cx, |store, cx| {
                store.save_template(
                    root.clone(),
                    Some(TemplateScheme::Default),
                    user_template("user.global", "Everywhere"),
                    cx,
                )
            })
            .await
            .unwrap();

        let project = names(&store, Some("/p"), cx);
        assert!(project.contains(&"Only here".to_string()));
        assert!(!project.contains(&"Everywhere".to_string()));
        for root in [None, Some("/other")] {
            let listed = names(&store, root, cx);
            assert!(listed.contains(&"Everywhere".to_string()));
            assert!(!listed.contains(&"Only here".to_string()));
        }
        store.read_with(cx, |store, _| {
            assert_eq!(store.scheme(Some("/p")), TemplateScheme::Project);
        });
    }

    #[gpui::test]
    async fn test_includes_and_code_templates(cx: &mut TestAppContext) {
        let (_fs, store) = store(None, cx).await;
        let header = TemplateFragment {
            name: "File Header".to_string(),
            body: "// header\n".to_string(),
            ..TemplateFragment::default()
        };
        store
            .update(cx, |store, cx| {
                store.save_include(None, Some("File Header".to_string()), header.clone(), cx)
            })
            .await
            .unwrap();
        store.read_with(cx, |store, _| {
            assert_eq!(store.includes(None)[0].body, "// header\n");
            assert!(store.is_modified_include(None, "File Header"));
        });

        let duplicate = store
            .update(cx, |store, cx| store.save_include(None, None, header, cx))
            .await;
        assert!(duplicate.is_err());

        store
            .update(cx, |store, cx| {
                store.remove_include(None, "File Header".to_string(), cx)
            })
            .await
            .unwrap();
        assert!(store.read_with(cx, |store, _| store.includes(None).is_empty()));

        store
            .update(cx, |store, cx| {
                store.save_code_template(
                    None,
                    "Vitest Test".to_string(),
                    "changed\n".to_string(),
                    cx,
                )
            })
            .await
            .unwrap();
        store.read_with(cx, |store, _| {
            assert!(store.is_modified_code_template(None, "Vitest Test"));
        });
    }

    #[gpui::test]
    async fn test_malformed_file_is_reported_and_never_overwritten(cx: &mut TestAppContext) {
        let (fs, store) = store(Some("{ not json"), cx).await;
        store.read_with(cx, |store, _| {
            assert!(store.load_error().is_some());
            assert_eq!(store.templates(None).len(), 31);
        });
        let saved = store
            .update(cx, |store, cx| {
                store.save_template(None, None, user_template("user.one", "Mine"), cx)
            })
            .await;
        assert!(saved.is_err());
        assert_eq!(fs.load(Path::new(PATH)).await.unwrap(), "{ not json");

        fs.atomic_write(PATH.into(), "{}".to_string())
            .await
            .unwrap();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(store.read_with(cx, |store, _| store.load_error().is_none()));
    }
}

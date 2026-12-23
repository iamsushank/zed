use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result};
use collections::{HashMap, IndexMap};
use fs::Fs;
use futures::{StreamExt as _, lock::Mutex};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Task, WeakEntity,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    builtins::builtin_templates,
    index::TemplateIndex,
    model::LiveTemplate,
    postfix::{PostfixIndex, PostfixSettings, PostfixTemplate, builtin_postfix_templates},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpansionKey {
    #[default]
    Tab,
    /// Templates are only inserted from a popup or the completion list.
    None,
}

/// The contents of the user's file: what differs from the built-in templates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveTemplateFile {
    pub expansion_key: ExpansionKey,
    pub show_in_completion: bool,
    /// Added templates, and edited built-in ones under the id of the built-in template.
    pub templates: IndexMap<String, LiveTemplate>,
    /// Ids of removed built-in templates.
    pub deleted: Vec<String>,
    #[serde(skip_serializing_if = "PostfixSettings::is_default")]
    pub postfix: PostfixSettings,
    /// Fields this version does not know, kept so that saving does not drop them.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl Default for LiveTemplateFile {
    fn default() -> Self {
        Self {
            expansion_key: ExpansionKey::default(),
            show_in_completion: true,
            templates: IndexMap::default(),
            deleted: Vec::new(),
            postfix: PostfixSettings::default(),
            other: serde_json::Map::new(),
        }
    }
}

struct GlobalLiveTemplateStore(Entity<LiveTemplateStore>);

impl Global for GlobalLiveTemplateStore {}

/// The live templates and the postfix templates: the built-in ones with the user's changes applied. Observers are notified
/// when the templates, the options or the load error change.
pub struct LiveTemplateStore {
    fs: Arc<dyn Fs>,
    path: PathBuf,
    builtins: Vec<Arc<LiveTemplate>>,
    file: LiveTemplateFile,
    templates: Vec<Arc<LiveTemplate>>,
    by_id: HashMap<String, Arc<LiveTemplate>>,
    index: Arc<TemplateIndex>,
    postfix_builtins: Vec<Arc<PostfixTemplate>>,
    postfix_index: Arc<PostfixIndex>,
    load_error: Option<SharedString>,
    /// Held from reading the file until its contents are applied, so that changes made at the same
    /// time are not lost and an older version of the file never replaces a newer one.
    file_access: Arc<Mutex<()>>,
    _watch_file: Task<()>,
}

/// Loads the templates and keeps them up to date with `live_templates.json` in the config
/// directory.
pub fn init(fs: Arc<dyn Fs>, cx: &mut App) {
    crate::file_templates::init(fs.clone(), cx);
    let path = paths::config_dir().join("live_templates.json");
    let store = cx.new(|cx| LiveTemplateStore::new(fs, path, cx));
    cx.set_global(GlobalLiveTemplateStore(store));
}

impl LiveTemplateStore {
    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalLiveTemplateStore>()
            .map(|store| store.0.clone())
    }

    fn new(fs: Arc<dyn Fs>, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let watch_file = cx.spawn({
            let fs = fs.clone();
            let path = path.clone();
            async move |this, cx| Self::watch_file(this, fs, path, cx).await
        });
        let mut this = Self {
            fs,
            path,
            builtins: builtin_templates().into_iter().map(Arc::new).collect(),
            file: LiveTemplateFile::default(),
            templates: Vec::new(),
            by_id: HashMap::default(),
            index: Arc::default(),
            postfix_builtins: builtin_postfix_templates()
                .into_iter()
                .map(Arc::new)
                .collect(),
            postfix_index: Arc::default(),
            load_error: None,
            file_access: Arc::default(),
            _watch_file: watch_file,
        };
        this.rebuild();
        this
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

    fn apply(&mut self, file: LiveTemplateFile, cx: &mut Context<Self>) {
        let recovered = self.load_error.take().is_some();
        if self.file != file {
            self.file = file;
            self.rebuild();
            cx.notify();
        } else if recovered {
            cx.notify();
        }
    }

    fn rebuild(&mut self) {
        let is_builtin = |id: &String| self.builtins.iter().any(|builtin| builtin.id == *id);
        self.templates = self
            .builtins
            .iter()
            .filter(|builtin| {
                !self.file.deleted.contains(&builtin.id)
                    && !self.file.templates.contains_key(&builtin.id)
            })
            .cloned()
            .chain(
                self.file
                    .templates
                    .iter()
                    .filter(|(id, _)| !(is_builtin(id) && self.file.deleted.contains(id)))
                    .map(|(id, template)| {
                        Arc::new(LiveTemplate {
                            id: id.clone(),
                            ..template.clone()
                        })
                    }),
            )
            .collect();
        self.by_id = self
            .templates
            .iter()
            .map(|template| (template.id.clone(), template.clone()))
            .collect();
        self.index = Arc::new(TemplateIndex::new(&self.templates));
        self.postfix_index = Arc::new(PostfixIndex::new(
            &self.postfix_builtins,
            &self.file.postfix,
        ));
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Why the user's file could not be read. The templates are then those of the last version
    /// that could.
    pub fn load_error(&self) -> Option<&SharedString> {
        self.load_error.as_ref()
    }

    pub fn templates(&self) -> &[Arc<LiveTemplate>] {
        &self.templates
    }

    pub fn template(&self, id: &str) -> Option<&Arc<LiveTemplate>> {
        self.by_id.get(id)
    }

    pub fn index(&self) -> &Arc<TemplateIndex> {
        &self.index
    }

    pub fn expansion_key(&self) -> ExpansionKey {
        self.file.expansion_key
    }

    pub fn show_in_completion(&self) -> bool {
        self.file.show_in_completion
    }

    pub fn is_builtin(&self, id: &str) -> bool {
        self.builtins.iter().any(|builtin| builtin.id == id)
    }

    /// Whether the user added the template or edited it.
    pub fn is_customized(&self, id: &str) -> bool {
        self.file.templates.contains_key(id)
    }

    pub fn is_modified_builtin(&self, id: &str) -> bool {
        self.is_builtin(id) && self.is_customized(id)
    }

    pub fn new_template_id() -> String {
        format!("user.{}", uuid::Uuid::new_v4())
    }

    /// Adds a template, or replaces the one with the same id.
    pub fn save_template(
        &mut self,
        template: LiveTemplate,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let is_unchanged_builtin = self
            .builtins
            .iter()
            .any(|builtin| builtin.as_ref() == &template);
        self.change_file(cx, move |file| {
            file.deleted.retain(|id| *id != template.id);
            if is_unchanged_builtin {
                file.templates.shift_remove(&template.id);
            } else {
                file.templates.insert(template.id.clone(), template);
            }
        })
    }

    /// Enables or disables several templates in one write.
    pub fn set_templates_enabled(
        &mut self,
        ids: &[String],
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let templates = ids
            .iter()
            .filter_map(|id| self.template(id))
            .filter(|template| template.enabled != enabled)
            .map(|template| LiveTemplate {
                enabled,
                ..template.as_ref().clone()
            })
            .collect::<Vec<_>>();
        let builtins = self.builtins.clone();
        self.change_file(cx, move |file| {
            for template in templates {
                if builtins.iter().any(|builtin| builtin.as_ref() == &template) {
                    file.templates.shift_remove(&template.id);
                } else {
                    file.templates.insert(template.id.clone(), template);
                }
            }
        })
    }

    pub fn remove_template(&mut self, id: String, cx: &mut Context<Self>) -> Task<Result<()>> {
        let is_builtin = self.is_builtin(&id);
        self.change_file(cx, move |file| {
            file.templates.shift_remove(&id);
            if is_builtin && !file.deleted.contains(&id) {
                file.deleted.push(id);
            }
        })
    }

    /// Restores an edited or removed built-in template.
    pub fn reset_template(&mut self, id: String, cx: &mut Context<Self>) -> Task<Result<()>> {
        if !self.is_builtin(&id) {
            return Task::ready(Err(anyhow::anyhow!("{id:?} is not a built-in template")));
        }
        self.change_file(cx, move |file| {
            file.templates.shift_remove(&id);
            file.deleted.retain(|deleted| *deleted != id);
        })
    }

    /// Returns the id of the copy.
    pub fn duplicate_template(&mut self, id: &str, cx: &mut Context<Self>) -> Task<Result<String>> {
        let Some(template) = self.template(id) else {
            return Task::ready(Err(anyhow::anyhow!("no live template {id:?}")));
        };
        let copy = LiveTemplate {
            id: Self::new_template_id(),
            ..template.as_ref().clone()
        };
        let id = copy.id.clone();
        let save = self.save_template(copy, cx);
        cx.background_spawn(async move {
            save.await?;
            Ok(id)
        })
    }

    pub fn set_expansion_key(
        &mut self,
        expansion_key: ExpansionKey,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change_file(cx, move |file| file.expansion_key = expansion_key)
    }

    pub fn set_show_in_completion(
        &mut self,
        show_in_completion: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change_file(cx, move |file| file.show_in_completion = show_in_completion)
    }

    pub fn postfix_settings(&self) -> &PostfixSettings {
        &self.file.postfix
    }

    pub fn postfix_index(&self) -> &Arc<PostfixIndex> {
        &self.postfix_index
    }

    /// Every postfix template of a group, including disabled ones, the built-in ones first.
    pub fn postfix_templates(&self, group: &str) -> Vec<PostfixTemplate> {
        let added = self.file.postfix.templates.iter().map(|(id, template)| {
            let mut template = template.clone();
            template.id = id.clone();
            template
        });
        self.postfix_builtins
            .iter()
            .map(|template| template.as_ref().clone())
            .chain(added)
            .filter(|template| template.group == group)
            .collect()
    }

    pub fn change_postfix_settings(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut PostfixSettings) + Send + 'static,
    ) -> Task<Result<()>> {
        self.change_file(cx, move |file| change(&mut file.postfix))
    }

    pub fn new_postfix_template_id(group: &str) -> String {
        format!("custom.{group}.{}", uuid::Uuid::new_v4())
    }

    /// Adds a postfix template, or replaces the added one with the same id.
    pub fn save_postfix_template(
        &mut self,
        template: PostfixTemplate,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change_postfix_settings(cx, move |settings| {
            settings.templates.insert(template.id.clone(), template);
        })
    }

    pub fn remove_postfix_template(
        &mut self,
        id: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change_postfix_settings(cx, move |settings| {
            settings.templates.shift_remove(&id);
            settings.disabled.retain(|disabled| *disabled != id);
        })
    }

    pub fn set_postfix_template_enabled(
        &mut self,
        id: String,
        is_enabled: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change_postfix_settings(cx, move |settings| {
            settings.disabled.retain(|disabled| *disabled != id);
            if !is_enabled {
                settings.disabled.push(id);
            }
        })
    }

    /// Changes the file as it is on disk now. Fails without writing when it cannot be read, since
    /// that would lose whatever it contains.
    fn change_file(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut LiveTemplateFile) + Send + 'static,
    ) -> Task<Result<()>> {
        let fs = self.fs.clone();
        let path = self.path.clone();
        let file_access = self.file_access.clone();
        cx.spawn(async move |this, cx| {
            let _guard = file_access.lock().await;
            let file = cx
                .background_spawn(async move {
                    let mut file = read_file(fs.as_ref(), &path).await?;
                    change(&mut file);
                    write_file(fs.as_ref(), path, &file).await?;
                    anyhow::Ok(file)
                })
                .await?;
            this.update(cx, |this, cx| this.apply(file, cx))
        })
    }
}

pub(crate) async fn read_file<File: DeserializeOwned + Default>(
    fs: &dyn Fs,
    path: &Path,
) -> Result<File> {
    let exists = fs
        .metadata(path)
        .await
        .with_context(|| format!("Failed to read {}", path.display()))?
        .is_some();
    if !exists {
        return Ok(File::default());
    }
    let text = fs
        .load(path)
        .await
        .with_context(|| format!("Failed to read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("Failed to parse {}", path.display()))
}

pub(crate) async fn write_file<File: Serialize>(
    fs: &dyn Fs,
    path: PathBuf,
    file: &File,
) -> Result<()> {
    let text = serde_json::to_string_pretty(file)? + "\n";
    // Writing replaces the file, which would turn a symbolic link into a regular file.
    let target = fs.canonicalize(&path).await.unwrap_or(path);
    fs.atomic_write(target.clone(), text)
        .await
        .with_context(|| format!("Failed to write {}", target.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use serde_json::json;

    const PATH: &str = "/config/live_templates.json";

    async fn store(
        contents: Option<&str>,
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<LiveTemplateStore>) {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/config", json!({})).await;
        if let Some(contents) = contents {
            fs.insert_file(PATH, contents.as_bytes().to_vec()).await;
        }
        let store = cx.new(|cx| LiveTemplateStore::new(fs.clone(), PATH.into(), cx));
        cx.run_until_parked();
        (fs, store)
    }

    async fn write(fs: &FakeFs, contents: &str, cx: &mut TestAppContext) {
        fs.atomic_write(PATH.into(), contents.to_string())
            .await
            .unwrap();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }

    fn abbreviations(
        store: &Entity<LiveTemplateStore>,
        language: &str,
        abbreviation: &str,
        cx: &TestAppContext,
    ) -> Vec<String> {
        store.read_with(cx, |store, _| {
            store
                .index()
                .with_abbreviation(language, abbreviation)
                .iter()
                .map(|template| template.body.clone())
                .collect()
        })
    }

    fn user_template(id: &str, abbreviation: &str, body: &str) -> LiveTemplate {
        LiveTemplate {
            id: id.into(),
            abbreviation: abbreviation.into(),
            body: body.into(),
            contexts: vec!["rust".into()],
            ..LiveTemplate::default()
        }
    }

    #[gpui::test]
    async fn test_builtins_without_a_file(cx: &mut TestAppContext) {
        let (fs, store) = store(None, cx).await;
        assert_eq!(abbreviations(&store, "rust", "loop", cx).len(), 1);
        store.read_with(cx, |store, _| {
            assert_eq!(store.load_error(), None);
            assert_eq!(store.expansion_key(), ExpansionKey::Tab);
            assert!(store.show_in_completion());
        });
        assert!(!fs.is_file(Path::new(PATH)).await);
    }

    #[gpui::test]
    async fn test_file_is_loaded_and_watched(cx: &mut TestAppContext) {
        let (fs, store) = store(
            Some(
                r#"{
                    "expansion_key": "none",
                    "templates": {
                        "mine": {"abbreviation": "hi", "body": "hello", "contexts": ["rust"]}
                    },
                    "deleted": ["rust.loop"]
                }"#,
            ),
            cx,
        )
        .await;
        assert_eq!(abbreviations(&store, "rust", "hi", cx), ["hello"]);
        assert_eq!(abbreviations(&store, "rust", "loop", cx), [""; 0]);
        store.read_with(cx, |store, _| {
            assert_eq!(store.expansion_key(), ExpansionKey::None)
        });

        write(&fs, "{}", cx).await;
        assert_eq!(abbreviations(&store, "rust", "hi", cx), [""; 0]);
        assert_eq!(abbreviations(&store, "rust", "loop", cx).len(), 1);
        store.read_with(cx, |store, _| {
            assert_eq!(store.expansion_key(), ExpansionKey::Tab)
        });
    }

    #[gpui::test]
    async fn test_malformed_file_keeps_the_last_state(cx: &mut TestAppContext) {
        let (fs, store) = store(None, cx).await;
        store
            .update(cx, |store, cx| {
                store.save_template(user_template("mine", "hi", "hello"), cx)
            })
            .await
            .unwrap();

        for malformed in ["", "{ not json", r#"{"templates": {"mine": {"body": 1}}}"#] {
            write(&fs, malformed, cx).await;
            store.read_with(cx, |store, _| {
                assert!(store.load_error().is_some_and(|error| error.contains(PATH)))
            });
            assert_eq!(abbreviations(&store, "rust", "hi", cx), ["hello"]);

            let result = store
                .update(cx, |store, cx| {
                    store.remove_template("rust.loop".into(), cx)
                })
                .await;
            assert!(result.is_err());
            assert_eq!(fs.load(Path::new(PATH)).await.unwrap(), malformed);
        }

        write(&fs, "{}", cx).await;
        store.read_with(cx, |store, _| assert_eq!(store.load_error(), None));
        assert_eq!(abbreviations(&store, "rust", "hi", cx), [""; 0]);
    }

    #[gpui::test]
    async fn test_changes_are_saved(cx: &mut TestAppContext) {
        let (fs, store) = store(Some(r#"{"future": {"option": 1}}"#), cx).await;
        let load_text = async || fs.load(Path::new(PATH)).await.unwrap();

        // Started together: neither may overwrite the other.
        let (first, second) = store.update(cx, |store, cx| {
            (
                store.save_template(user_template("mine", "hi", "hello"), cx),
                store.set_show_in_completion(false, cx),
            )
        });
        first.await.unwrap();
        second.await.unwrap();
        let text = load_text().await;
        let saved: LiveTemplateFile = serde_json::from_str(&text).unwrap();
        assert!(saved.templates.contains_key("mine"));
        assert!(!saved.show_in_completion);
        assert_eq!(saved.other.get("future"), Some(&json!({"option": 1})));

        let edited = store.read_with(cx, |store, _| LiveTemplate {
            body: "loop {}".into(),
            ..store.template("rust.loop").unwrap().as_ref().clone()
        });
        store
            .update(cx, |store, cx| store.save_template(edited, cx))
            .await
            .unwrap();
        assert_eq!(abbreviations(&store, "rust", "loop", cx), ["loop {}"]);
        store.read_with(cx, |store, _| {
            assert!(store.is_modified_builtin("rust.loop"));
            assert!(!store.is_modified_builtin("mine"));
        });

        store
            .update(cx, |store, cx| {
                store.remove_template("rust.loop".into(), cx)
            })
            .await
            .unwrap();
        assert_eq!(abbreviations(&store, "rust", "loop", cx), [""; 0]);

        store
            .update(cx, |store, cx| store.reset_template("rust.loop".into(), cx))
            .await
            .unwrap();
        let builtin = store.read_with(cx, |store, _| {
            assert!(!store.is_modified_builtin("rust.loop"));
            store.template("rust.loop").unwrap().as_ref().clone()
        });
        store
            .update(cx, |store, cx| store.save_template(builtin, cx))
            .await
            .unwrap();
        store.read_with(cx, |store, _| {
            assert!(!store.is_modified_builtin("rust.loop"))
        });

        let copy = store
            .update(cx, |store, cx| store.duplicate_template("mine", cx))
            .await
            .unwrap();
        assert_ne!(copy, "mine");
        assert_eq!(abbreviations(&store, "rust", "hi", cx), ["hello", "hello"]);

        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let reloaded: LiveTemplateFile = serde_json::from_str(&load_text().await).unwrap();
        store.read_with(cx, |store, _| {
            assert_eq!(store.load_error(), None);
            assert_eq!(store.file.templates.len(), 2);
            assert_eq!(store.file.expansion_key, reloaded.expansion_key);
            assert!(store.file.deleted.is_empty());
        });
    }

    #[gpui::test]
    async fn test_postfix_templates_are_saved(cx: &mut TestAppContext) {
        let (fs, store) = store(
            Some(r#"{"postfix": {"show_in_completion": false, "future": 1}}"#),
            cx,
        )
        .await;
        let ids = |cx: &TestAppContext| {
            store.read_with(cx, |store, _| {
                store
                    .postfix_index()
                    .templates("rust")
                    .iter()
                    .filter(|template| template.key == "if")
                    .map(|template| template.id.clone())
                    .collect::<Vec<_>>()
            })
        };
        store.read_with(cx, |store, _| {
            let settings = store.postfix_settings();
            assert!(settings.enabled && settings.expand_with_tab);
            assert!(!settings.show_in_completion);
        });
        assert_eq!(ids(cx), ["rust.if"]);

        let template = PostfixTemplate {
            id: "mine".into(),
            group: "rust".into(),
            key: "if".into(),
            body: "when($EXPR$)".into(),
            ..PostfixTemplate::default()
        };
        store
            .update(cx, |store, cx| store.save_postfix_template(template, cx))
            .await
            .unwrap();
        store
            .update(cx, |store, cx| {
                store.set_postfix_template_enabled("rust.if".into(), false, cx)
            })
            .await
            .unwrap();
        assert_eq!(ids(cx), ["mine"]);
        let text = fs.load(Path::new(PATH)).await.unwrap();
        let saved: LiveTemplateFile = serde_json::from_str(&text).unwrap();
        assert_eq!(saved.postfix.other.get("future"), Some(&json!(1)));
        assert_eq!(saved.postfix.templates["mine"].body, "when($EXPR$)");
        store.read_with(cx, |store, _| {
            let templates = store.postfix_templates("rust");
            assert_eq!(templates.last().map(|template| &*template.id), Some("mine"));
            assert!(templates.iter().any(|template| template.id == "rust.if"));
        });

        write(&fs, r#"{"postfix": {"enabled": "yes"}}"#, cx).await;
        store.read_with(cx, |store, _| assert!(store.load_error().is_some()));
        assert_eq!(ids(cx), ["mine"]);

        write(&fs, &text, cx).await;
        for id in ["mine", "rust.if"] {
            store
                .update(cx, |store, cx| {
                    store.set_postfix_template_enabled(id.into(), id == "rust.if", cx)
                })
                .await
                .unwrap();
        }
        assert_eq!(ids(cx), ["rust.if"]);
        store
            .update(cx, |store, cx| {
                store.remove_postfix_template("mine".into(), cx)
            })
            .await
            .unwrap();
        store.read_with(cx, |store, _| {
            assert!(store.postfix_settings().templates.is_empty());
            assert!(store.postfix_settings().disabled.is_empty());
        });

        // The file has no section for what was never changed.
        write(&fs, "{}", cx).await;
        store
            .update(cx, |store, cx| store.set_show_in_completion(false, cx))
            .await
            .unwrap();
        assert!(!fs.load(Path::new(PATH)).await.unwrap().contains("postfix"));
    }
}

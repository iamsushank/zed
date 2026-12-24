//! Goes from a `{{variable}}` to its value, and from the path of a file to the file.

use crate::{
    RequestFile,
    references::{self, Reference},
};
use anyhow::Result;
use collections::{HashMap, HashSet};
use editor::{GotoDefinitionKind, SemanticsProvider};
use futures::future::Shared;
use gpui::{App, AppContext as _, Entity, Task, WeakEntity};
use http_requests::env;
use language::{Buffer, BufferRow, Location, Point, PointUtf16, ToPoint as _, Unclipped};
use project::{LocationLink, Project};
use std::{ops::Range, path::PathBuf, rc::Rc, sync::Arc};

const MAX_LINE_BYTES: u32 = 64 << 10;

pub struct RequestNavigation {
    pub inner: Option<Rc<dyn SemanticsProvider>>,
    pub project: WeakEntity<Project>,
    pub file: WeakEntity<RequestFile>,
}

/// A place in another file, which has to be opened to point to it.
struct Place {
    path: PathBuf,
    range: Range<PointUtf16>,
}

impl RequestNavigation {
    fn request_definitions(
        &self,
        buffer: &Entity<Buffer>,
        position: text::Anchor,
        cx: &mut App,
    ) -> Option<Task<Result<Option<Vec<LocationLink>>>>> {
        let file = self.file.upgrade()?;
        let snapshot = buffer.read(cx).snapshot();
        let point = position.to_point(&snapshot);
        let length = snapshot.line_len(point.row);
        if length > MAX_LINE_BYTES {
            return None;
        }
        let line: String = snapshot
            .text_for_range(Point::new(point.row, 0)..Point::new(point.row, length))
            .collect();
        let (columns, reference) = references::reference_at(&line, point.column as usize)?;
        let source = file.read(cx).source(cx).ok()?;
        let anchors = |row: u32, columns: Range<u32>| {
            snapshot.anchor_after(Point::new(row, columns.start))
                ..snapshot.anchor_before(Point::new(row, columns.end))
        };
        let origin = Location {
            buffer: buffer.clone(),
            range: anchors(point.row, columns.start as u32..columns.end as u32),
        };
        let mut in_file = Vec::new();
        let places = match reference {
            Reference::File(path) => {
                let folder = source
                    .file
                    .as_deref()
                    .and_then(|file| file.parent())
                    .or(source.root.as_deref())?;
                let path = folder.join(path);
                cx.background_spawn(async move {
                    let path = std::fs::canonicalize(path)
                        .ok()
                        .filter(|path| path.is_file());
                    path.map(|path| Place {
                        path,
                        range: Default::default(),
                    })
                    .into_iter()
                    .collect::<Vec<_>>()
                })
            }
            Reference::Variable(name) => {
                let environment = file.update(cx, |file, cx| file.environment(cx));
                // The last one is the one that counts.
                in_file = references::file_variable_definitions(&source.text, name)
                    .pop()
                    .map(|(row, columns)| Location {
                        buffer: buffer.clone(),
                        range: anchors(row, columns),
                    })
                    .into_iter()
                    .collect();
                if environment.is_none() && !in_file.is_empty() {
                    Task::ready(Vec::new())
                } else {
                    let name = name.to_owned();
                    // Without a file, the environments are those of the project folder.
                    let file = source
                        .file
                        .or_else(|| Some(source.root.as_ref()?.join("unsaved.http")))?;
                    let root = source.root;
                    cx.background_spawn(async move {
                        env::variable_definitions(
                            &file,
                            root.as_deref(),
                            &name,
                            environment.as_deref(),
                        )
                        .into_iter()
                        .map(|definition| Place {
                            path: definition.path,
                            range: PointUtf16::new(definition.line, definition.columns.start)
                                ..PointUtf16::new(definition.line, definition.columns.end),
                        })
                        .collect()
                    })
                }
            }
        };
        let project = self.project.clone();
        Some(cx.spawn(async move |cx| {
            let places = places.await;
            let mut targets = Vec::new();
            for place in places {
                let buffer = project
                    .update(cx, |project, cx| project.open_local_buffer(&place.path, cx))?
                    .await?;
                let range = buffer.read_with(cx, |buffer, _| {
                    let clip = |point| buffer.clip_point_utf16(Unclipped(point), text::Bias::Left);
                    buffer.anchor_after(clip(place.range.start))
                        ..buffer.anchor_before(clip(place.range.end))
                });
                targets.push(Location { buffer, range });
            }
            if targets.is_empty() {
                targets = in_file;
            }
            Ok((!targets.is_empty()).then(|| {
                targets
                    .into_iter()
                    .map(|target| LocationLink {
                        origin: Some(origin.clone()),
                        target,
                    })
                    .collect()
            }))
        }))
    }
}

impl SemanticsProvider for RequestNavigation {
    fn hover(
        &self,
        buffer: &Entity<Buffer>,
        position: text::Anchor,
        cx: &mut App,
    ) -> Option<Task<Option<Vec<project::Hover>>>> {
        self.inner.as_ref()?.hover(buffer, position, cx)
    }

    fn debugger_hover(
        &self,
        buffer: &Entity<Buffer>,
        position: text::Anchor,
        cx: &mut App,
    ) -> Option<Task<Option<project::DebuggerHover>>> {
        self.inner.as_ref()?.debugger_hover(buffer, position, cx)
    }

    fn inline_values(
        &self,
        buffer: Entity<Buffer>,
        range: Range<text::Anchor>,
        cx: &mut App,
    ) -> Option<Task<Result<Vec<project::InlayHint>>>> {
        self.inner.as_ref()?.inline_values(buffer, range, cx)
    }

    fn applicable_inlay_chunks(
        &self,
        buffer: &Entity<Buffer>,
        ranges: &[Range<text::Anchor>],
        cx: &mut App,
    ) -> Vec<Range<BufferRow>> {
        self.inner
            .as_ref()
            .map(|inner| inner.applicable_inlay_chunks(buffer, ranges, cx))
            .unwrap_or_default()
    }

    fn invalidate_inlay_hints(&self, for_buffers: &HashSet<text::BufferId>, cx: &mut App) {
        if let Some(inner) = &self.inner {
            inner.invalidate_inlay_hints(for_buffers, cx);
        }
    }

    fn inlay_hints(
        &self,
        invalidate: project::InvalidationStrategy,
        buffer: Entity<Buffer>,
        ranges: Vec<Range<text::Anchor>>,
        known_chunks: Option<(clock::Global, HashSet<Range<BufferRow>>)>,
        cx: &mut App,
    ) -> Option<HashMap<Range<BufferRow>, Task<Result<project::lsp_store::CacheInlayHints>>>> {
        self.inner
            .as_ref()?
            .inlay_hints(invalidate, buffer, ranges, known_chunks, cx)
    }

    fn semantic_tokens(
        &self,
        buffer: Entity<Buffer>,
        cx: &mut App,
    ) -> Option<
        Shared<
            Task<std::result::Result<project::lsp_store::BufferSemanticTokens, Arc<anyhow::Error>>>,
        >,
    > {
        self.inner.as_ref()?.semantic_tokens(buffer, cx)
    }

    fn supports_inlay_hints(&self, buffer: &Entity<Buffer>, cx: &mut App) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.supports_inlay_hints(buffer, cx))
    }

    fn supports_semantic_tokens(&self, buffer: &Entity<Buffer>, cx: &mut App) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.supports_semantic_tokens(buffer, cx))
    }

    fn document_highlights(
        &self,
        buffer: &Entity<Buffer>,
        position: text::Anchor,
        cx: &mut App,
    ) -> Option<Task<Result<Vec<project::DocumentHighlight>>>> {
        self.inner
            .as_ref()?
            .document_highlights(buffer, position, cx)
    }

    fn definitions(
        &self,
        buffer: &Entity<Buffer>,
        position: text::Anchor,
        kind: GotoDefinitionKind,
        cx: &mut App,
    ) -> Option<Task<Result<Option<Vec<LocationLink>>>>> {
        self.request_definitions(buffer, position, cx)
            .or_else(|| self.inner.as_ref()?.definitions(buffer, position, kind, cx))
    }

    fn range_for_rename(
        &self,
        buffer: &Entity<Buffer>,
        position: text::Anchor,
        cx: &mut App,
    ) -> Task<Result<Option<editor::RenameTarget>>> {
        match &self.inner {
            Some(inner) => inner.range_for_rename(buffer, position, cx),
            None => Task::ready(Ok(None)),
        }
    }

    fn perform_rename(
        &self,
        buffer: &Entity<Buffer>,
        position: text::Anchor,
        new_name: String,
        language_server_id: Option<language::LanguageServerId>,
        cx: &mut App,
    ) -> Option<Task<Result<project::ProjectTransaction>>> {
        self.inner
            .as_ref()?
            .perform_rename(buffer, position, new_name, language_server_id, cx)
    }
}

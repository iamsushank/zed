use std::{
    cmp::Ordering,
    ops::Range,
    path::PathBuf,
    sync::{Arc, LazyLock},
};

use anyhow::Result;
use collections::{HashMap, HashSet, hash_map};
use futures::{StreamExt as _, stream};
use gpui::{AppContext as _, AsyncApp, Entity, EntityId, SharedString};
use itertools::Itertools as _;
use language::{Buffer, BufferSnapshot, OutlineItem};
use project::{Location, LocationLink, Project, ProjectPath, TypeHierarchyItem};
use regex::Regex;
use text::{Point, ToOffset as _, ToPoint as _};
use theme::Appearance;
use util::ResultExt as _;

use crate::code_vision::{DeclarationKind, DeclarationRole, classify_declaration};

const MAX_NAMES: usize = 8;
const MAX_SUPERTYPE_LEVELS: usize = 3;
const CONCURRENT_SUPERTYPE_REQUESTS: usize = 4;
const MAX_SIGNATURE_LENGTH: usize = 4096;

static ANNOTATION: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"@[\w.]+(\([^)]*\))?").log_err());
static GO_RECEIVER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\s*func\s*\(\s*(?:\w+\s+)?\*?\s*(\w+)").log_err());

/// The languages where a type can declare several methods of one name.
const OVERLOADING_LANGUAGES: &[&str] = &["Java", "Kotlin", "Scala", "Groovy", "C#", "C++"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum MarkerKind {
    Implemented,
    Overridden,
    Implementing,
    Overriding,
}

impl MarkerKind {
    pub(super) fn icon_path(self, appearance: Appearance) -> &'static str {
        match (self, appearance.is_light()) {
            (Self::Implemented, true) => "icons/gutter/implementedMethod.svg",
            (Self::Implemented, false) => "icons/gutter/implementedMethod_dark.svg",
            (Self::Overridden, true) => "icons/gutter/overridenMethod.svg",
            (Self::Overridden, false) => "icons/gutter/overridenMethod_dark.svg",
            (Self::Implementing, true) => "icons/gutter/implementingMethod.svg",
            (Self::Implementing, false) => "icons/gutter/implementingMethod_dark.svg",
            (Self::Overriding, true) => "icons/gutter/overridingMethod.svg",
            (Self::Overriding, false) => "icons/gutter/overridingMethod_dark.svg",
        }
    }
}

/// Where a marker leads. A position rather than an open buffer: an interface can have hundreds
/// of implementations, and holding their buffers would keep all those files open in the server.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct MarkerTarget {
    path: ProjectPath,
    absolute_path: PathBuf,
    range: Range<Point>,
}

impl MarkerTarget {
    fn new(snapshot: &BufferSnapshot, range: Range<Point>, cx: &gpui::App) -> Option<Self> {
        let file = project::File::from_dyn(snapshot.file())?;
        Some(Self {
            path: ProjectPath {
                worktree_id: file.worktree.read(cx).id(),
                path: file.path.clone(),
            },
            absolute_path: file.worktree.read(cx).absolutize(&file.path),
            range,
        })
    }

    pub(super) async fn open(
        &self,
        project: &Entity<Project>,
        cx: &mut AsyncApp,
    ) -> Result<Location> {
        let buffer = project
            .update(cx, |project, cx| {
                // The worktree of a file outside the project goes away with its last buffer.
                if project.worktree_for_id(self.path.worktree_id, cx).is_some() {
                    project.open_buffer(self.path.clone(), cx)
                } else {
                    project.open_local_buffer(&self.absolute_path, cx)
                }
            })
            .await?;
        let range = buffer.read_with(cx, |buffer, _| {
            let start = buffer.clip_point(self.range.start, text::Bias::Left);
            let end = buffer.clip_point(self.range.end, text::Bias::Right);
            buffer.anchor_before(start)..buffer.anchor_after(end)
        });
        Ok(Location { buffer, range })
    }

    fn declaration_line(&self) -> (&ProjectPath, u32) {
        (&self.path, self.range.start.row)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InheritanceMarker {
    pub(super) kind: MarkerKind,
    pub(super) name: SharedString,
    pub(super) targets: Vec<MarkerTarget>,
    pub(super) tooltip: SharedString,
    pub(super) chooser_title: SharedString,
}

impl InheritanceMarker {
    /// One icon stands for all markers of a kind on a line.
    pub(super) fn merge(markers: &[Arc<Self>]) -> Option<Arc<Self>> {
        let (first, rest) = markers.split_first()?;
        if rest.is_empty() {
            return Some(first.clone());
        }
        let mut seen = HashSet::default();
        let targets = markers
            .iter()
            .flat_map(|marker| &marker.targets)
            .filter(|target| seen.insert(target.declaration_line()))
            .cloned()
            .collect::<Vec<_>>();
        let tooltip = markers
            .iter()
            .map(|marker| format!("{} — {}", marker.name, marker.tooltip))
            .unique()
            .join("\n");
        Some(Arc::new(Self {
            kind: first.kind,
            name: first.name.clone(),
            chooser_title: format!("Choose Inheritance Target ({} found)", targets.len()).into(),
            targets,
            tooltip: tooltip.into(),
        }))
    }
}

/// How to find what a declaration implements or overrides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SuperLookup {
    None,
    /// Go satisfies interfaces implicitly: asked for the implementations of a concrete type or
    /// method, the server answers with the interfaces.
    Implementation,
    /// The trait named by a Rust `impl Trait for Type`.
    Definition(text::Anchor),
    /// The trait method that a method of a Rust `impl Trait for Type` provides.
    Declaration,
    /// The supertypes of the type declared at this position.
    TypeHierarchy(text::Anchor),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MarkerCandidate {
    pub(super) name: SharedString,
    pub(super) is_method: bool,
    is_abstract: bool,
    is_interface: bool,
    /// Can have implementations or overrides.
    pub(super) is_inheritable: bool,
    pub(super) supers: SuperLookup,
    parameters: Option<Vec<String>>,
}

impl MarkerCandidate {
    pub(super) fn inheritors_label(&self, count: usize) -> String {
        let is_implemented = if self.is_method {
            self.is_abstract
        } else {
            self.is_interface
        };
        let (singular, plural) = if is_implemented {
            ("implementation", "implementations")
        } else if self.is_method {
            ("override", "overrides")
        } else {
            ("inheritor", "inheritors")
        };
        if count == 1 {
            format!("1 {singular}")
        } else {
            format!("{count} {plural}")
        }
    }

    fn inheritors_marker(
        &self,
        targets: Vec<MarkerTarget>,
        names: &[String],
    ) -> Option<InheritanceMarker> {
        if targets.is_empty() {
            return None;
        }
        let names = name_list(names);
        let (kind, tooltip, chooser) = match (self.is_method, self.is_abstract) {
            (false, true) => (
                MarkerKind::Implemented,
                format!("Is implemented by {names}"),
                "Implementation",
            ),
            (false, false) => (
                MarkerKind::Overridden,
                format!("Is subclassed by {names}"),
                "Subclass",
            ),
            (true, true) => (
                MarkerKind::Implemented,
                format!("Is implemented in {names}"),
                "Implementation",
            ),
            (true, false) => (
                MarkerKind::Overridden,
                format!("Is overridden in {names}"),
                "Overriding Method",
            ),
        };
        Some(self.marker(kind, targets, tooltip, chooser))
    }

    fn supers_marker(
        &self,
        targets: Vec<MarkerTarget>,
        names: &[String],
        is_implementing: bool,
    ) -> Option<InheritanceMarker> {
        if targets.is_empty() {
            return None;
        }
        let names = name_list(names);
        let (kind, tooltip, chooser) = match (self.is_method, is_implementing) {
            (false, _) => (
                MarkerKind::Implementing,
                format!("Implements {names}"),
                "Implemented Interface",
            ),
            (true, true) => (
                MarkerKind::Implementing,
                format!("Implements method in {names}"),
                "Super Method",
            ),
            (true, false) => (
                MarkerKind::Overriding,
                format!("Overrides method in {names}"),
                "Super Method",
            ),
        };
        Some(self.marker(kind, targets, tooltip, chooser))
    }

    fn marker(
        &self,
        kind: MarkerKind,
        targets: Vec<MarkerTarget>,
        tooltip: String,
        chooser: &str,
    ) -> InheritanceMarker {
        InheritanceMarker {
            kind,
            name: self.name.clone(),
            chooser_title: format!(
                "Choose {chooser} of {} ({} found)",
                self.name,
                targets.len()
            )
            .into(),
            targets,
            tooltip: tooltip.into(),
        }
    }
}

fn name_list(names: &[String]) -> String {
    let names = names
        .iter()
        .unique()
        .sorted_by(
            |left, right| match left.to_lowercase().cmp(&right.to_lowercase()) {
                Ordering::Equal => left.cmp(right),
                ordering => ordering,
            },
        )
        .collect::<Vec<_>>();
    let shown = names.iter().take(MAX_NAMES).join(", ");
    if names.len() > MAX_NAMES {
        format!("{shown} and {} more", names.len() - MAX_NAMES)
    } else {
        shown
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypeForm {
    Interface,
    Class,
    /// Has methods, but nothing can extend it.
    Closed,
    TraitImplementation,
    InherentImplementation,
}

/// An outline entry that other entries can be members of.
#[derive(Clone, Debug)]
pub(super) struct TypeScope {
    form: TypeForm,
    name: String,
    position: text::Anchor,
}

impl TypeScope {
    pub(super) fn new(
        item: &OutlineItem<text::Anchor>,
        classification: Option<(DeclarationKind, DeclarationRole)>,
        snapshot: &BufferSnapshot,
    ) -> Option<Self> {
        let mut name = item_name(item, snapshot);
        let form = if let Some(implementation) = RustImplementation::parse(item, snapshot) {
            let is_trait_implementation = implementation.trait_offset.is_some();
            name = implementation.self_type;
            if is_trait_implementation {
                TypeForm::TraitImplementation
            } else {
                TypeForm::InherentImplementation
            }
        } else {
            match classification? {
                (DeclarationKind::Type, DeclarationRole::InterfaceLike) => TypeForm::Interface,
                (DeclarationKind::Type, DeclarationRole::Concrete) => {
                    if words(&declaration_prefix(item, snapshot)).any(|word| word == "class") {
                        TypeForm::Class
                    } else {
                        TypeForm::Closed
                    }
                }
                (DeclarationKind::Method | DeclarationKind::Function, _) => return None,
            }
        };
        Some(Self {
            form,
            name,
            position: item.selection_range.start,
        })
    }

    pub(super) fn role(&self) -> DeclarationRole {
        if self.form == TypeForm::Interface {
            DeclarationRole::InterfaceLike
        } else {
            DeclarationRole::Concrete
        }
    }
}

struct RustImplementation {
    self_type: String,
    /// Where the trait's own name starts, past the modules it is qualified with.
    trait_offset: Option<usize>,
}

impl RustImplementation {
    fn parse(item: &OutlineItem<text::Anchor>, snapshot: &BufferSnapshot) -> Option<Self> {
        if !is_language(snapshot, "Rust") {
            return None;
        }
        let prefix = declaration_prefix(item, snapshot);
        if words(&prefix).find(|word| *word != "unsafe") != Some("impl") {
            return None;
        }
        let header = snapshot
            .text_for_range(item.selection_range.clone())
            .collect::<String>();
        let Some(trait_end) = implemented_trait_end(&header) else {
            return Some(Self {
                self_type: header,
                trait_offset: None,
            });
        };
        let (trait_path, rest) = header.split_at_checked(trait_end)?;
        let generics_start = trait_path.find('<').unwrap_or(trait_path.len());
        let name_start = trait_path
            .get(..generics_start)?
            .rfind("::")
            .map_or(0, |index| index + 2);
        Some(Self {
            self_type: rest.trim_start().strip_prefix("for")?.trim().to_string(),
            trait_offset: Some(item.selection_range.start.to_offset(snapshot) + name_start),
        })
    }
}

/// The end of `Trait<…>` in `Trait<…> for Type`, ignoring the `for` of a bound within `<…>`.
fn implemented_trait_end(header: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut previous = ' ';
    for (index, character) in header.char_indices() {
        match character {
            '<' | '(' | '[' => depth += 1,
            '>' if previous == '-' => {}
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            'f' if depth == 0 && previous.is_whitespace() => {
                let is_keyword = header.get(index..).is_some_and(|rest| {
                    rest.strip_prefix("for")
                        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
                });
                if is_keyword {
                    return header.get(..index).map(|text| text.trim_end().len());
                }
            }
            _ => {}
        }
        previous = character;
    }
    None
}

fn is_language(snapshot: &BufferSnapshot, name: &str) -> bool {
    snapshot
        .language()
        .is_some_and(|language| language.name().as_ref() == name)
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .filter(|word| !word.is_empty())
}

fn item_name(item: &OutlineItem<text::Anchor>, snapshot: &BufferSnapshot) -> String {
    snapshot
        .text_for_range(item.selection_range.clone())
        .collect()
}

/// The declaration's text before its name. Arguments of annotations are not modifiers.
fn declaration_prefix(item: &OutlineItem<text::Anchor>, snapshot: &BufferSnapshot) -> String {
    let end = item.selection_range.start.to_offset(snapshot);
    let start = item.range.start.to_offset(snapshot).min(end);
    let prefix = snapshot.text_for_range(start..end).collect::<String>();
    match ANNOTATION.as_ref() {
        Some(annotation) => annotation.replace_all(&prefix, " ").into_owned(),
        None => prefix,
    }
}

/// A Rust method without a default body.
fn is_bodyless(item: &OutlineItem<text::Anchor>, snapshot: &BufferSnapshot) -> bool {
    snapshot
        .reversed_chars_at(item.range.end.to_offset(snapshot))
        .next()
        == Some(';')
}

pub(super) fn marker_candidate(
    item: &OutlineItem<text::Anchor>,
    kind: Option<DeclarationKind>,
    scope: Option<&TypeScope>,
    parent: Option<&TypeScope>,
    snapshot: &BufferSnapshot,
) -> Option<MarkerCandidate> {
    let name = item_name(item, snapshot);
    let candidate = MarkerCandidate {
        name: name.clone().into(),
        is_method: false,
        is_abstract: false,
        is_interface: false,
        is_inheritable: false,
        supers: SuperLookup::None,
        parameters: None,
    };
    let is_rust = is_language(snapshot, "Rust");

    if scope.is_some_and(|scope| scope.form == TypeForm::TraitImplementation) {
        let implementation = RustImplementation::parse(item, snapshot)?;
        return Some(MarkerCandidate {
            name: implementation.self_type.into(),
            supers: SuperLookup::Definition(snapshot.anchor_after(implementation.trait_offset?)),
            ..candidate
        });
    }

    if is_language(snapshot, "Go") && item.depth == 0 {
        let is_method = kind == Some(DeclarationKind::Method);
        let is_concrete_type = scope.is_some_and(|scope| scope.form != TypeForm::Interface);
        if is_method || is_concrete_type {
            return Some(MarkerCandidate {
                is_method,
                supers: SuperLookup::Implementation,
                ..candidate
            });
        }
    }

    if let Some(scope) = scope {
        if !matches!(scope.form, TypeForm::Interface | TypeForm::Class) {
            return None;
        }
        let prefix = declaration_prefix(item, snapshot);
        let is_interface = scope.form == TypeForm::Interface;
        return Some(MarkerCandidate {
            is_abstract: is_interface || words(&prefix).any(|word| word == "abstract"),
            is_interface,
            is_inheritable: !words(&prefix)
                .any(|word| matches!(word, "private" | "static" | "final")),
            ..candidate
        });
    }

    let owner = parent?;
    if !matches!(
        kind,
        Some(DeclarationKind::Method | DeclarationKind::Function)
    ) || name == owner.name
        || name == "constructor"
    {
        return None;
    }
    let is_interface_member = owner.form == TypeForm::Interface;
    if is_rust {
        return match owner.form {
            TypeForm::TraitImplementation => Some(MarkerCandidate {
                is_method: true,
                supers: SuperLookup::Declaration,
                ..candidate
            }),
            TypeForm::Interface => Some(MarkerCandidate {
                is_method: true,
                is_abstract: is_bodyless(item, snapshot),
                is_inheritable: true,
                ..candidate
            }),
            _ => None,
        };
    }
    let prefix = declaration_prefix(item, snapshot);
    let has_modifier = |modifier: &str| words(&prefix).any(|word| word == modifier);
    let is_hidden = has_modifier("private") || has_modifier("static");
    Some(MarkerCandidate {
        is_method: true,
        is_abstract: (is_interface_member && !has_modifier("default")) || has_modifier("abstract"),
        is_inheritable: matches!(owner.form, TypeForm::Interface | TypeForm::Class)
            && !is_hidden
            && !has_modifier("final"),
        supers: if is_hidden {
            SuperLookup::None
        } else {
            SuperLookup::TypeHierarchy(owner.position)
        },
        parameters: item_parameters(item, snapshot),
        ..candidate
    })
}

fn item_parameters(
    item: &OutlineItem<text::Anchor>,
    snapshot: &BufferSnapshot,
) -> Option<Vec<String>> {
    if !OVERLOADING_LANGUAGES
        .iter()
        .any(|name| is_language(snapshot, name))
    {
        return None;
    }
    let start = item.selection_range.end.to_offset(snapshot);
    let end = item.range.end.to_offset(snapshot);
    let signature = snapshot
        .text_for_range(start..end.max(start))
        .flat_map(str::chars)
        .take(MAX_SIGNATURE_LENGTH)
        .collect::<String>();
    parameter_types(&signature)
}

/// The types in the first `(…)` of a signature: parameter names do not tell overloads apart.
fn parameter_types(signature: &str) -> Option<Vec<String>> {
    let mut parameters = Vec::new();
    let mut parameter = String::new();
    let mut depth = 0usize;
    let mut started = false;
    for character in signature.chars() {
        if !started {
            started = character == '(';
            continue;
        }
        match character {
            ')' if depth == 0 => {
                parameters.push(parameter);
                return Some(
                    parameters
                        .iter()
                        .filter(|parameter| !parameter.trim().is_empty())
                        .map(|parameter| parameter_type(parameter))
                        .collect(),
                );
            }
            ',' if depth == 0 => {
                parameters.push(std::mem::take(&mut parameter));
                continue;
            }
            '(' | '<' | '[' => depth += 1,
            ')' | '>' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        parameter.push(character);
    }
    None
}

fn parameter_type(parameter: &str) -> String {
    let parameter = match ANNOTATION.as_ref() {
        Some(annotation) => annotation.replace_all(parameter, " ").into_owned(),
        None => parameter.to_string(),
    };
    if let Some((_, declared_type)) = parameter.split_once(':') {
        return declared_type.split_whitespace().join(" ");
    }
    let mut parts = parameter
        .split_whitespace()
        .filter(|word| *word != "final")
        .collect::<Vec<_>>();
    if parts.len() > 1 {
        parts.pop();
    }
    parts.join(" ")
}

/// A found declaration, with what its text says about it.
struct DescribedTarget {
    target: MarkerTarget,
    /// The type itself, or the type a method belongs to.
    type_name: String,
    is_bodyless: bool,
}

async fn describe_locations(
    locations: Vec<Location>,
    is_method: bool,
    cx: &mut AsyncApp,
) -> Vec<DescribedTarget> {
    let mut snapshots: HashMap<EntityId, BufferSnapshot> = HashMap::default();
    let mut targets = Vec::new();
    for location in locations {
        let buffer_id = location.buffer.entity_id();
        let snapshot = match snapshots.entry(buffer_id) {
            hash_map::Entry::Occupied(entry) => entry.into_mut(),
            hash_map::Entry::Vacant(entry) => {
                location
                    .buffer
                    .read_with(cx, |buffer, _| buffer.parsing_idle())
                    .await;
                entry.insert(location.buffer.read_with(cx, |buffer, _| buffer.snapshot()))
            }
        };
        let snapshot = &*snapshot;
        let range = location.range.start.to_point(snapshot)..location.range.end.to_point(snapshot);
        if let Some(target) = cx.update(|cx| MarkerTarget::new(snapshot, range, cx)) {
            targets.push((buffer_id, target));
        }
    }
    cx.background_spawn(async move {
        targets
            .into_iter()
            .filter_map(|(buffer_id, target)| {
                let snapshot = snapshots.get(&buffer_id)?;
                let (type_name, is_bodyless) = describe_target(snapshot, &target, is_method);
                Some(DescribedTarget {
                    target,
                    type_name,
                    is_bodyless,
                })
            })
            .collect()
    })
    .await
}

fn describe_target(
    snapshot: &BufferSnapshot,
    target: &MarkerTarget,
    is_method: bool,
) -> (String, bool) {
    let position = target.range.start;
    if !is_method && let Some(name) = identifier_at(snapshot, position) {
        return (name, false);
    }
    let symbols = snapshot.symbols_containing(position, None);
    let declared_here = symbols
        .iter()
        .rfind(|item| item.selection_range.start.to_point(snapshot) == position);
    // Without an outline entry the method counts as required.
    let is_bodyless = declared_here.is_none_or(|item| is_bodyless(item, snapshot));

    let line_range =
        Point::new(position.row, 0)..Point::new(position.row, snapshot.line_len(position.row));
    let line = snapshot.text_for_range(line_range).collect::<String>();
    let receiver = is_language(snapshot, "Go")
        .then(|| GO_RECEIVER.as_ref()?.captures(&line)?.get(1))
        .flatten();
    let type_name = if let Some(receiver) = receiver {
        receiver.as_str().to_string()
    } else {
        symbols
            .iter()
            .rev()
            .filter(|item| item.selection_range.start.to_point(snapshot) != position)
            .find_map(|item| {
                let classification = classify_item(item, None, snapshot);
                TypeScope::new(item, classification, snapshot)
            })
            .map(|scope| scope.name)
            .or_else(|| Some(target.path.path.file_stem()?.to_string()))
            .unwrap_or_default()
    };
    (type_name, is_bodyless)
}

fn identifier_at(snapshot: &BufferSnapshot, position: Point) -> Option<String> {
    let name = snapshot
        .chars_at(position)
        .take_while(|character| character.is_alphanumeric() || matches!(character, '_' | '$'))
        .collect::<String>();
    (!name.is_empty() && !name.starts_with(char::is_numeric)).then_some(name)
}

pub(super) fn classify_item(
    item: &OutlineItem<text::Anchor>,
    parent_role: Option<DeclarationRole>,
    snapshot: &BufferSnapshot,
) -> Option<(DeclarationKind, DeclarationRole)> {
    let name_start = item.selection_range.start.to_point(snapshot);
    let name_end = item.selection_range.end.to_point(snapshot);
    if name_start.row != name_end.row {
        return None;
    }
    let before = snapshot
        .text_for_range(Point::new(name_start.row, 0)..name_start)
        .collect::<String>();
    let after = snapshot
        .text_for_range(name_end..Point::new(name_end.row, snapshot.line_len(name_end.row)))
        .collect::<String>();
    classify_declaration(&before, &after, item.depth, parent_role)
}

/// Servers answer an implementation request on a declaration with the declaration itself too.
fn locations_except_declaration(
    links: Vec<LocationLink>,
    buffer: &Entity<Buffer>,
    name: text::Anchor,
    cx: &AsyncApp,
) -> Vec<Location> {
    let mut seen = HashSet::default();
    let declaration = (
        buffer.entity_id(),
        buffer.read_with(cx, |buffer, _| name.to_point(buffer).row),
    );
    links
        .into_iter()
        .map(|link| link.target)
        .filter(|location| {
            let line = (
                location.buffer.entity_id(),
                location
                    .buffer
                    .read_with(cx, |buffer, _| location.range.start.to_point(buffer).row),
            );
            line != declaration && seen.insert(line)
        })
        .collect()
}

pub(super) async fn find_inheritors(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    name: text::Anchor,
    candidate: &MarkerCandidate,
    cx: &mut AsyncApp,
) -> Result<Option<InheritanceMarker>> {
    let links = project
        .update(cx, |project, cx| project.implementations(buffer, name, cx))
        .await?
        .unwrap_or_default();
    let locations = locations_except_declaration(links, buffer, name, cx);
    let (targets, names): (Vec<_>, Vec<_>) = describe_locations(locations, candidate.is_method, cx)
        .await
        .into_iter()
        .map(|described| (described.target, described.type_name))
        .unzip();
    Ok(candidate.inheritors_marker(targets, &names))
}

/// Finds what a declaration implements where one request answers it, that is for every
/// lookup but [`SuperLookup::TypeHierarchy`].
pub(super) async fn find_supers(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    name: text::Anchor,
    candidate: &MarkerCandidate,
    cx: &mut AsyncApp,
) -> Result<Option<InheritanceMarker>> {
    let request = project.update(cx, |project, cx| match candidate.supers {
        SuperLookup::None | SuperLookup::TypeHierarchy(_) => None,
        SuperLookup::Implementation => Some(project.implementations(buffer, name, cx)),
        SuperLookup::Definition(position) => Some(project.definitions(buffer, position, cx)),
        SuperLookup::Declaration => Some(project.declarations(buffer, name, cx)),
    });
    let Some(request) = request else {
        return Ok(None);
    };
    let links = request.await?.unwrap_or_default();
    let locations = locations_except_declaration(links, buffer, name, cx);
    let described = describe_locations(locations, candidate.is_method, cx).await;
    let is_implementing = candidate.supers != SuperLookup::Declaration
        || described.iter().any(|described| described.is_bodyless);
    let (targets, names): (Vec<_>, Vec<_>) = described
        .into_iter()
        .map(|described| (described.target, described.type_name))
        .unzip();
    Ok(candidate.supers_marker(targets, &names, is_implementing))
}

struct SupertypeMember {
    name: String,
    parameters: Option<Vec<String>>,
    is_abstract: bool,
    owner: String,
    target: MarkerTarget,
}

/// Finds the methods that the `methods` of the type at `owner` implement or override. Walks the
/// supertypes once for all of them, as every method of a type asks the same question.
pub(super) async fn find_super_methods(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    owner: text::Anchor,
    methods: Vec<(text::Anchor, MarkerCandidate)>,
    cx: &mut AsyncApp,
) -> Result<Vec<(text::Anchor, Option<InheritanceMarker>)>> {
    let mut level = project
        .update(cx, |project, cx| {
            project.prepare_type_hierarchy(buffer, owner, cx)
        })
        .await?
        .unwrap_or_default();
    let mut unresolved = methods;
    let mut resolved = Vec::new();
    let mut seen = HashSet::default();
    for _ in 0..MAX_SUPERTYPE_LEVELS {
        if level.is_empty() || unresolved.is_empty() {
            break;
        }
        let requests = level.into_iter().map(|item| {
            let project = project.clone();
            let mut cx = cx.clone();
            async move {
                project
                    .update(&mut cx, |project, cx| project.supertypes(item, cx))
                    .await
            }
        });
        let answers = stream::iter(requests)
            .buffered(CONCURRENT_SUPERTYPE_REQUESTS)
            .collect::<Vec<_>>()
            .await;
        let mut supertypes = Vec::new();
        for answer in answers {
            for supertype in answer?.unwrap_or_default() {
                let row = supertype.buffer.read_with(cx, |buffer, _| {
                    supertype.selection_range.start.to_point(buffer).row
                });
                if seen.insert((supertype.buffer.entity_id(), row)) {
                    supertypes.push(supertype);
                }
            }
        }

        let mut members = Vec::with_capacity(supertypes.len());
        for supertype in &supertypes {
            members.push(supertype_members(supertype, cx).await);
        }
        unresolved.retain(|(name, candidate)| {
            let supers = members
                .iter()
                .flat_map(|members| overridden_members(members, candidate))
                .collect::<Vec<_>>();
            if supers.is_empty() {
                return true;
            }
            let is_implementing = supers.iter().any(|member| member.is_abstract);
            let (targets, owners): (Vec<_>, Vec<_>) = supers
                .into_iter()
                .map(|member| (member.target.clone(), member.owner.clone()))
                .unzip();
            resolved.push((
                *name,
                candidate.supers_marker(targets, &owners, is_implementing),
            ));
            false
        });
        level = supertypes;
    }
    resolved.extend(unresolved.into_iter().map(|(name, _)| (name, None)));
    Ok(resolved)
}

fn overridden_members<'a>(
    members: &'a [SupertypeMember],
    candidate: &MarkerCandidate,
) -> Vec<&'a SupertypeMember> {
    let named = members
        .iter()
        .filter(|member| member.name == candidate.name.as_ref())
        .collect::<Vec<_>>();
    let Some(parameters) = &candidate.parameters else {
        return named;
    };
    let exact = named
        .iter()
        .copied()
        .filter(|member| member.parameters.as_ref() == Some(parameters))
        .collect::<Vec<_>>();
    if !exact.is_empty() {
        return exact;
    }
    // Another number of parameters is another method, but `save(Order)` may still override the
    // `save(T)` of a generic type.
    named
        .into_iter()
        .filter(|member| {
            member
                .parameters
                .as_ref()
                .is_none_or(|other| other.len() == parameters.len())
        })
        .collect()
}

/// The methods declared directly in a type. Read from the syntax tree of its file, which the
/// hierarchy's answer has opened already, so it takes no request for the file's symbols.
async fn supertype_members(
    supertype: &TypeHierarchyItem,
    cx: &mut AsyncApp,
) -> Vec<SupertypeMember> {
    supertype
        .buffer
        .read_with(cx, |buffer, _| buffer.parsing_idle())
        .await;
    let snapshot = supertype
        .buffer
        .read_with(cx, |buffer, _| buffer.snapshot());
    let row = supertype.selection_range.start.to_point(&snapshot).row;
    let is_interface = supertype.kind == lsp::SymbolKind::INTERFACE;
    let owner = supertype
        .name
        .split(['(', '<', '['])
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    let methods = cx
        .background_spawn({
            let snapshot = snapshot.clone();
            async move { methods_of_type_at(&snapshot, row, is_interface) }
        })
        .await;
    cx.update(|cx| {
        methods
            .into_iter()
            .filter_map(|method| {
                Some(SupertypeMember {
                    name: method.name,
                    parameters: method.parameters,
                    is_abstract: method.is_abstract,
                    owner: owner.clone(),
                    target: MarkerTarget::new(&snapshot, method.range, cx)?,
                })
            })
            .collect()
    })
}

struct TypeMethod {
    name: String,
    parameters: Option<Vec<String>>,
    is_abstract: bool,
    range: Range<Point>,
}

fn methods_of_type_at(snapshot: &BufferSnapshot, row: u32, is_interface: bool) -> Vec<TypeMethod> {
    let line = Point::new(row, 0)..Point::new(row, snapshot.line_len(row));
    let Some(declaration) = snapshot
        .outline_items_containing(line, false, None)
        .into_iter()
        .filter(|item| item.selection_range.start.to_point(snapshot).row == row)
        .find_map(|item| {
            let scope = TypeScope::new(&item, classify_item(&item, None, snapshot), snapshot)?;
            Some((item, scope))
        })
    else {
        return Vec::new();
    };
    let (declaration, scope) = declaration;
    let is_interface = is_interface || scope.form == TypeForm::Interface;
    let start = declaration.range.start.to_offset(snapshot);
    let end = declaration.range.end.to_offset(snapshot);
    let members = snapshot.outline_items_containing(start..end, false, None);
    let Some(depth) = members
        .iter()
        .find(|item| item.selection_range == declaration.selection_range)
        .map(|item| item.depth + 1)
    else {
        return Vec::new();
    };
    members
        .iter()
        .filter(|item| {
            item.depth == depth
                && item.range.start.to_offset(snapshot) >= start
                && item.range.end.to_offset(snapshot) <= end
        })
        .filter(|item| {
            matches!(
                classify_item(item, Some(scope.role()), snapshot),
                Some((DeclarationKind::Method | DeclarationKind::Function, _))
            )
        })
        .map(|item| {
            let prefix = declaration_prefix(item, snapshot);
            let has_modifier = |modifier: &str| words(&prefix).any(|word| word == modifier);
            TypeMethod {
                name: item_name(item, snapshot),
                parameters: item_parameters(item, snapshot),
                is_abstract: (is_interface && !has_modifier("default")) || has_modifier("abstract"),
                range: item.selection_range.start.to_point(snapshot)
                    ..item.selection_range.end.to_point(snapshot),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn lists_names_sorted_without_duplicates() {
        assert_eq!(
            name_list(&names(&["Square", "circle", "Square"])),
            "circle, Square"
        );
        assert_eq!(
            name_list(&names(&["j", "i", "h", "g", "f", "e", "d", "c", "b", "a"])),
            "a, b, c, d, e, f, g, h and 2 more"
        );
    }

    #[test]
    fn finds_the_trait_of_an_implementation() {
        let trait_of =
            |header: &'static str| implemented_trait_end(header).and_then(|end| header.get(..end));
        assert_eq!(trait_of("Shape for Square"), Some("Shape"));
        assert_eq!(
            trait_of("Call<dyn for<'a> Fn(&'a str) -> u8> for Square"),
            Some("Call<dyn for<'a> Fn(&'a str) -> u8>")
        );
        assert_eq!(trait_of("Square"), None);
        assert_eq!(trait_of("Vec<format>"), None);
    }

    #[test]
    fn reads_parameter_types() {
        assert_eq!(
            parameter_types("(final Map<K, V> values, @Nullable String name) {"),
            Some(names(&["Map<K, V>", "String"]))
        );
        assert_eq!(parameter_types("()"), Some(Vec::new()));
        assert_eq!(
            parameter_types("(value: T, other: Int): T"),
            Some(names(&["T", "Int"]))
        );
        assert_eq!(parameter_types(" = 3"), None);
    }

    fn candidate(is_method: bool, is_abstract: bool, is_interface: bool) -> MarkerCandidate {
        MarkerCandidate {
            name: "eat".into(),
            is_method,
            is_abstract,
            is_interface,
            is_inheritable: true,
            supers: SuperLookup::None,
            parameters: None,
        }
    }

    fn target(row: u32) -> MarkerTarget {
        MarkerTarget {
            path: ProjectPath {
                worktree_id: project::WorktreeId::from_usize(0),
                path: util::rel_path::rel_path("animal.go").into(),
            },
            absolute_path: PathBuf::from("animal.go"),
            range: Point::new(row, 0)..Point::new(row, 3),
        }
    }

    #[test]
    fn words_markers_by_what_they_are_on() {
        let inheritors = |candidate: MarkerCandidate| {
            let marker = candidate
                .inheritors_marker(vec![target(1), target(2)], &names(&["Dog", "Cat"]))
                .expect("targets");
            (
                marker.kind,
                marker.tooltip.to_string(),
                marker.chooser_title.to_string(),
            )
        };
        assert_eq!(
            inheritors(candidate(false, true, true)),
            (
                MarkerKind::Implemented,
                "Is implemented by Cat, Dog".to_string(),
                "Choose Implementation of eat (2 found)".to_string()
            )
        );
        assert_eq!(
            inheritors(candidate(false, false, false)),
            (
                MarkerKind::Overridden,
                "Is subclassed by Cat, Dog".to_string(),
                "Choose Subclass of eat (2 found)".to_string()
            )
        );
        assert_eq!(
            inheritors(candidate(true, false, false)),
            (
                MarkerKind::Overridden,
                "Is overridden in Cat, Dog".to_string(),
                "Choose Overriding Method of eat (2 found)".to_string()
            )
        );
        let overriding = candidate(true, false, false)
            .supers_marker(vec![target(1)], &names(&["Animal"]), false)
            .expect("target");
        assert_eq!(overriding.kind, MarkerKind::Overriding);
        assert_eq!(overriding.tooltip, "Overrides method in Animal");
        assert_eq!(
            overriding.chooser_title,
            "Choose Super Method of eat (1 found)"
        );
        assert_eq!(
            candidate(true, true, false).supers_marker(Vec::new(), &[], true),
            None
        );
    }

    #[test]
    fn labels_inheritors() {
        assert_eq!(
            candidate(false, true, true).inheritors_label(1),
            "1 implementation"
        );
        assert_eq!(
            candidate(true, false, false).inheritors_label(2),
            "2 overrides"
        );
        assert_eq!(
            candidate(false, true, false).inheritors_label(3),
            "3 inheritors"
        );
    }

    #[test]
    fn merges_markers_of_one_line() {
        let marker = |rows: &[u32], name: &str| {
            Arc::new(
                candidate(false, true, true)
                    .inheritors_marker(
                        rows.iter().map(|row| target(*row)).collect(),
                        &names(&[name]),
                    )
                    .expect("targets"),
            )
        };
        let merged = InheritanceMarker::merge(&[marker(&[1, 2], "Dog"), marker(&[2, 3], "Cat")])
            .expect("markers");
        assert_eq!(merged.targets, [target(1), target(2), target(3)]);
        assert_eq!(merged.chooser_title, "Choose Inheritance Target (3 found)");
        assert_eq!(
            merged.tooltip,
            "eat — Is implemented by Dog\neat — Is implemented by Cat"
        );
    }
}

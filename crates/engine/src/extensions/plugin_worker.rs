//! Plugin runs away from the UI thread. A run (`plugin.run`, `plugins.runLast`) or a panel's
//! callback (`plugin.event`) works on a copy of the session: the same commands, permissions, web
//! requests and limits (60 seconds, the instruction budget) apply there. The command then runs on
//! the UI thread and takes the finished work in as its one undo step. A document changed meanwhile
//! keeps the user's change: the plugin's edit is refused, not merged.
//!
//! Some runs stay on the UI thread, as before: in a live session (others' edits arrive all the
//! time, and the plugin's are merged with them as they happen), in the middle of a gesture, a text
//! or a vector edit, and for a plugin that ships libraries (enabling one reads files with the
//! caller's own access).

use std::sync::Arc;

use lantern_fig_doc::{Document, NodeId};
use serde_json::Value;

use super::plugins::{OpenPanel, Runtime};
use crate::live::LiveLink;
use crate::params::string;
use crate::{DocState, EngineError, Result, Session, ViewState};

/// A plugin command and what it needs of the session.
pub(crate) struct Staged {
    command: String,
    params: Value,
    plugin: String,
    session: Copied,
    link: Option<Box<dyn LiveLink>>,
}

/// The parts of a session a plugin's commands read and change.
struct Copied {
    docs: Vec<DocState>,
    active: usize,
    prefs: crate::Prefs,
    ui_dark: Option<bool>,
    clipboard: crate::Clipboard,
    default_props: crate::DefaultProps,
    recent_colors: Vec<lantern_fig_color::Color>,
    libraries: crate::library::Cache,
    plugins: Runtime,
}

/// A plugin command that ran on a [`Staged`] session.
pub struct Finished {
    command: String,
    plugin: String,
    name: String,
    result: Result<Value>,
    /// The document it worked on, as it was.
    base: Base,
    session: Copied,
    copied_layers: bool,
    message: Option<String>,
    ui_requests: Vec<crate::UiRequest>,
    journal: Vec<(String, Value)>,
}

struct Base {
    uid: u64,
    doc: Arc<Document>,
    selection: Vec<NodeId>,
    page: NodeId,
    view: ViewState,
    recent_colors: Vec<lantern_fig_color::Color>,
}

/// `command` with `params`, ready for a worker. `None`: it runs on the UI thread (see the module's
/// documentation), or it will refuse its parameters there.
pub(crate) fn stage(s: &mut Session, command: &str, params: &Value) -> Option<Staged> {
    let ds = s.ds().ok()?;
    if ds.interaction.is_some() || ds.text_edit.is_some() || ds.text_preview.is_some() || ds.preview.is_some() || ds.vector_edit.is_some() {
        return None;
    }
    if s.live().doc_uid.is_some() {
        return None;
    }
    let plugin = match command {
        "plugins.runLast" => s.plugins.last.as_ref()?.0.clone(),
        _ => string(params, "id")?,
    };
    let manifest = &s.prefs.plugins.iter().find(|p| p.manifest.id == plugin)?.manifest;
    if !manifest.permissions.libraries.is_empty() {
        return None;
    }
    // Web requests go through a link of the worker's own.
    let link = if manifest.permissions.network.is_some() { Some(s.live.link()?.for_worker()?) } else { None };
    let mut panels = Vec::new();
    if command == "plugin.event" {
        let open = s.plugins.panels.iter_mut().find(|o| o.manifest.id == plugin)?;
        panels.push(open.lend(params)?);
    }
    let session = Copied {
        docs: s.docs.clone(),
        active: s.active,
        prefs: s.prefs.clone(),
        ui_dark: s.ui_dark,
        clipboard: s.clipboard.clone(),
        default_props: s.default_props.clone(),
        recent_colors: s.recent_colors.clone(),
        libraries: s.libraries.clone(),
        plugins: Runtime {
            modules: s.plugins.modules.clone(),
            last: s.plugins.last.clone(),
            install_dir: s.plugins.install_dir.clone(),
            panels,
            closed: Some(Vec::new()),
            ..Runtime::default()
        },
    };
    Some(Staged { command: command.into(), params: params.clone(), plugin, session, link })
}

impl Staged {
    /// Run the command (on the worker, confined to the caller's file access roots there).
    pub(crate) fn run(self) -> Finished {
        let Self { command, params, plugin, session, link } = self;
        let mut s = Session::empty();
        s.docs = session.docs;
        s.active = session.active;
        s.prefs = session.prefs;
        s.ui_dark = session.ui_dark;
        s.clipboard = session.clipboard;
        s.default_props = session.default_props;
        s.recent_colors = session.recent_colors;
        s.libraries = session.libraries;
        s.plugins = session.plugins;
        if let Some(link) = link {
            s.live.install(link);
        }
        let name = s.prefs.plugins.iter().find(|p| p.manifest.id == plugin).map_or_else(|| plugin.clone(), |p| p.manifest.name.clone());
        let base = s.docs.get(s.active).map(|d| Base {
            uid: d.uid,
            doc: d.doc.clone(),
            selection: d.selection.clone(),
            page: d.page,
            view: d.view.clone(),
            recent_colors: s.recent_colors.clone(),
        });
        let layers = s.clipboard.layers_generation;
        let result = s.execute(&command, &params);
        let copied_layers = s.clipboard.layers_generation != layers;
        // `stage` had a document in front; without one there is nothing it could have changed.
        let base = base.unwrap_or_else(|| Base {
            uid: 0,
            doc: Arc::new(Document::new("")),
            selection: Vec::new(),
            page: NodeId(0),
            view: ViewState::default(),
            recent_colors: Vec::new(),
        });
        Finished {
            command,
            plugin,
            name,
            result,
            base,
            copied_layers,
            message: s.message,
            ui_requests: s.ui_requests,
            journal: s.journal,
            session: Copied {
                docs: s.docs,
                active: s.active,
                prefs: s.prefs,
                ui_dark: s.ui_dark,
                clipboard: s.clipboard,
                default_props: s.default_props,
                recent_colors: s.recent_colors,
                libraries: s.libraries,
                plugins: s.plugins,
            },
        }
    }
}

impl Finished {
    /// Whether this is the work done for `command` on the plugin `params` names.
    pub(crate) fn is(&self, command: &str) -> bool {
        self.command == command
    }

    /// Take the run into `s`: its panel, settings and dialogs, then its edit as one undo step.
    pub(crate) fn apply(self, s: &mut Session) -> Result<Value> {
        let Self { command, plugin, name, result, base, session, copied_layers, message, ui_requests, journal } = self;
        let Copied { docs, prefs, clipboard, recent_colors, mut plugins, .. } = session;
        // Panels and settings are the plugin's own: they go on from where it got to.
        let closed = command == "plugin.event" || plugins.closed.as_ref().is_some_and(|c| c.contains(&plugin));
        settle_panel(s, &command, &plugin, plugins.panels.pop(), closed);
        s.plugins.last = plugins.last;
        s.plugins.unsaved |= plugins.unsaved;
        let settings = prefs.plugin_settings.get(&plugin).cloned();
        if s.prefs.plugin_settings.get(&plugin) != settings.as_ref() {
            match settings {
                Some(mine) => s.prefs.plugin_settings.insert(plugin.clone(), mine),
                None => s.prefs.plugin_settings.remove(&plugin),
            };
        }
        let mut answer = result?;
        if let Some(after) = docs.into_iter().find(|d| d.uid == base.uid) {
            take_edit(s, &name, &base, after)?;
        }
        if copied_layers {
            s.clipboard = clipboard;
        }
        if recent_colors != base.recent_colors {
            s.recent_colors = recent_colors;
        }
        if message.is_some() {
            s.message = message;
        }
        s.ui_requests.extend(ui_requests);
        // The commands it ran are in the log, as when it runs in place (its own entry follows).
        s.journal.extend(journal.into_iter().filter(|(id, _)| *id != command));
        if answer["panel"].is_null()
            && let Some(open) = s.plugins.panel(&plugin)
        {
            answer["panel"] = open.describe();
        }
        Ok(answer)
    }
}

/// Put the panel the run left (`None`: `closed`, or it never touched it) in the place of the one that
/// was open. A panel the user closed while its plugin worked stays closed.
fn settle_panel(s: &mut Session, command: &str, plugin: &str, panel: Option<OpenPanel>, closed: bool) {
    let at = s.plugins.panels.iter().position(|o| o.manifest.id == plugin);
    match (panel, at) {
        (Some(panel), Some(at)) if command == "plugin.event" => {
            if let Some(slot) = s.plugins.panels.get_mut(at) {
                *slot = panel;
            }
        }
        (Some(_), None) if command == "plugin.event" => {}
        (Some(panel), _) => {
            s.plugins.panels.retain(|o| o.manifest.id != plugin);
            s.plugins.panels.push(panel);
        }
        (None, _) if closed => s.plugins.panels.retain(|o| o.manifest.id != plugin),
        (None, _) => {}
    }
}

/// Make the document the run changed the user's, unless that changed since it started.
fn take_edit(s: &mut Session, name: &str, base: &Base, after: DocState) -> Result<()> {
    let edited = !Arc::ptr_eq(&base.doc, &after.doc);
    let Some(i) = s.docs.iter().position(|d| d.uid == base.uid) else {
        return if edited { Err(EngineError::Other(format!("the file was closed while {name} ran: nothing was changed"))) } else { Ok(()) };
    };
    let front = s.docs.get(s.active).map(|d| d.uid);
    let DocState { doc, selection, page, view, history, .. } = after;
    if edited {
        if !s.docs.get(i).is_some_and(|d| Arc::ptr_eq(&d.doc, &base.doc)) {
            return Err(EngineError::Other(format!("the file changed while {name} ran, so its changes weren't made: run it again")));
        }
        let label = history.undo.last().map_or_else(|| name.to_string(), |step| step.label.clone());
        s.active = i;
        let taken = s.grouped(&label, |s| {
            let ds = s.ds_mut()?;
            ds.doc = doc;
            (ds.selection, ds.page) = (selection.clone(), page);
            Ok(())
        });
        s.active = front.and_then(|uid| s.docs.iter().position(|d| d.uid == uid)).unwrap_or(i);
        taken?;
    }
    // What it selected and where it looked, unless the user moved on.
    if let Some(ds) = s.docs.iter_mut().find(|d| d.uid == base.uid) {
        if !edited && selection != base.selection && ds.selection == base.selection {
            ds.selection = selection;
        }
        if !edited && page != base.page && ds.page == base.page {
            ds.page = page;
        }
        if view != base.view && ds.view == base.view {
            ds.view = view;
        }
        ds.clean_selection();
    }
    Ok(())
}

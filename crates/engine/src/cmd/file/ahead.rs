//! Work a command needs done before it touches the session, done away from the UI thread: files
//! read and decoded, an image traced, the font folders walked. The command then runs on the UI
//! thread as always (its checks, undo step and answer are its own) and takes the finished work
//! from [`Session::read_ahead`] instead of doing it.

use std::collections::HashMap;

use super::open::{PreparedOpen, prepare_open_path};
use super::{Result, recovered};

/// Finished work waiting for the commands it was done for.
#[derive(Default)]
pub struct ReadAhead {
    opened: HashMap<String, Result<PreparedOpen>>,
    recovered: HashMap<String, Result<lantern_fig_format::Loaded>>,
    #[cfg(not(target_arch = "wasm32"))]
    next: Option<Next>,
}

impl ReadAhead {
    /// Read the document at `path` for `file.open`.
    pub fn read_document(&mut self, path: &str) {
        if !self.opened.contains_key(path) {
            let read = crate::guard::run("file.open", || prepare_open_path(path.to_string(), None, false));
            self.opened.insert(path.to_string(), read);
        }
    }

    /// Read the recovery copy at `path` for `file.recover`.
    pub fn read_recovery(&mut self, path: &str) {
        if !self.recovered.contains_key(path) {
            let read = crate::guard::run("file.recover", || recovered(path));
            self.recovered.insert(path.to_string(), read);
        }
    }

    /// The document at `path` read before, once.
    pub(super) fn document(&mut self, path: &str) -> Option<Result<PreparedOpen>> {
        self.opened.remove(path)
    }

    /// The recovery copy at `path`: as read before, else read now.
    pub(crate) fn recovered(&mut self, path: &str) -> Result<lantern_fig_format::Loaded> {
        self.recovered.remove(path).unwrap_or_else(|| recovered(path))
    }

    /// How many files it holds.
    pub fn len(&self) -> usize {
        self.opened.len() + self.recovered.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use next::{Next, Work};

#[cfg(not(target_arch = "wasm32"))]
mod next {
    use serde_json::{Value, json};

    use super::super::open::{ImportDestination, ImportedEdit};
    use super::super::{boolean, string};
    use super::{PreparedOpen, ReadAhead, Result};
    use crate::Session;
    use crate::cmd::image::Traced;

    /// The work done for the one command that runs next.
    pub enum Next {
        Open(Result<PreparedOpen>),
        /// The edit, and the document it was made for.
        Import(ImportDestination, Result<ImportedEdit>),
        Traced(Traced),
        Fonts(lantern_fig_text::Rescan),
        /// A plugin command that ran on a copy of the session.
        Plugin(Box<crate::plugin_worker::Finished>),
    }

    /// Work for a worker thread.
    pub type Work = Box<dyn FnOnce() -> Next + Send>;

    impl ReadAhead {
        /// Keep `next` for the command about to run; `None` drops what the last one left.
        pub fn set_next(&mut self, next: Option<Next>) {
            self.next = next;
        }

        pub(in crate::cmd::file) fn open(&mut self) -> Option<Result<PreparedOpen>> {
            match self.next.take() {
                Some(Next::Open(read)) => Some(read),
                other => {
                    self.next = other;
                    None
                }
            }
        }

        pub(crate) fn fonts(&mut self) -> Option<lantern_fig_text::Rescan> {
            match self.next.take() {
                Some(Next::Fonts(rescan)) => Some(rescan),
                other => {
                    self.next = other;
                    None
                }
            }
        }

        /// The run of a plugin done for `command`.
        pub(crate) fn plugin(&mut self, command: &str) -> Option<Box<crate::plugin_worker::Finished>> {
            match self.next.take() {
                Some(Next::Plugin(finished)) if finished.is(command) => Some(finished),
                other => {
                    self.next = other;
                    None
                }
            }
        }

        pub(crate) fn traced(&mut self) -> Option<Traced> {
            match self.next.take() {
                Some(Next::Traced(traced)) => Some(traced),
                other => {
                    self.next = other;
                    None
                }
            }
        }
    }

    impl Session {
        /// What `command` does at length before it touches the session, to run on a worker: give
        /// the result to [`ReadAhead::set_next`], then run the command. `None`: nothing to do
        /// first (another command, a file that is open already, parameters it will refuse).
        pub fn work_ahead(&mut self, command: &str, params: &Value) -> Option<Work> {
            match command {
                "file.open" | "file.openRecent" => {
                    let path = string(params, "path");
                    if path.as_deref().is_some_and(|path| {
                        self.docs.iter().filter_map(|d| d.path.as_deref()).any(|open| crate::file_access::same_file(open, path))
                    }) {
                        return None;
                    }
                    let params = if command == "file.openRecent" {
                        json!({"path": path?, "higherFigLimits": boolean(params, "higherFigLimits").unwrap_or(false)})
                    } else if path.is_some() || string(params, "data").is_some() {
                        params.clone()
                    } else {
                        return None;
                    };
                    Some(Box::new(move || Next::Open(crate::guard::run("file.open", || PreparedOpen::read(&params)))))
                }
                "file.import" => {
                    let ds = self.ds().ok()?;
                    if string(params, "path").is_none() && string(params, "data").is_none() {
                        return None;
                    }
                    let (destination, params) = (ImportDestination::new(ds, ds.page), params.clone());
                    Some(Box::new(move || {
                        let edit = crate::guard::run("file.import", || destination.clone().prepare(&params));
                        Next::Import(destination, edit)
                    }))
                }
                "image.vectorize" => crate::cmd::image::trace_ahead(self, params).map(|work| Box::new(move || Next::Traced(work())) as Work),
                "plugin.run" | "plugins.runLast" | "plugin.event" => {
                    let staged = crate::plugin_worker::stage(self, command, params)?;
                    Some(Box::new(move || Next::Plugin(Box::new(staged.run()))))
                }
                "text.rescanFonts" => Some(Box::new(|| Next::Fonts(lantern_fig_text::rescan_system_fonts()))),
                _ => None,
            }
        }

        /// The import made for this very document, page and revision, when one was.
        pub(crate) fn import_ahead(&mut self) -> Option<Result<ImportedEdit>> {
            match self.read_ahead.next.take() {
                Some(Next::Import(destination, edit)) => {
                    self.ds().is_ok_and(|d| destination.current(d) && destination.page() == d.page).then_some(edit)
                }
                other => {
                    self.read_ahead.next = other;
                    None
                }
            }
        }
    }
}

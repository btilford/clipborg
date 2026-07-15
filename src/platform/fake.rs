//! A [`Selection`] with no operating system behind it.
//!
//! Its job is to make the capture *policy* testable without a compositor, a pasteboard, or a
//! password manager. In particular it counts reads — which is how we assert the property that
//! actually matters about a sensitive clip: not that it fails to reach the db, but that its
//! bytes were never read in the first place.

use std::cell::Cell;

use anyhow::Result;

use super::{Hints, Selection};

pub struct FakeSelection {
    pub mimes: Vec<String>,
    pub app: String,
    pub title: String,
    pub hints: Hints,
    pub content: Vec<u8>,
    reads: Cell<usize>,
}

impl FakeSelection {
    /// A plain text clip from an unremarkable app.
    pub fn text(content: &str) -> Self {
        Self {
            mimes: vec!["text/plain;charset=utf-8".into()],
            app: "someapp".into(),
            title: "a window".into(),
            hints: Hints::default(),
            content: content.as_bytes().to_vec(),
            reads: Cell::new(0),
        }
    }

    pub fn with_hints(mut self, hints: Hints) -> Self {
        self.hints = hints;
        self
    }

    pub fn with_app(mut self, app: &str) -> Self {
        self.app = app.into();
        self
    }

    pub fn with_mimes(mut self, mimes: &[&str]) -> Self {
        self.mimes = mimes.iter().map(|m| (*m).to_string()).collect();
        self
    }

    /// How many times the content was actually read. For a sensitive clip this must be 0.
    pub fn reads(&self) -> usize {
        self.reads.get()
    }
}

impl Selection for FakeSelection {
    fn mimes(&self) -> &[String] {
        &self.mimes
    }

    fn app(&self) -> &str {
        &self.app
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn hints(&self) -> Hints {
        self.hints
    }

    fn read(&self, _mime: &str) -> Result<Vec<u8>> {
        self.reads.set(self.reads.get() + 1);
        Ok(self.content.clone())
    }
}

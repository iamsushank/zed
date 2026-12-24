//! Limits what the files behind one request or one `run` may take in memory.

use crate::{CancellationToken, Error, Result};
use std::cell::Cell;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

pub(crate) const MAX_BYTES: usize = 64 << 20;

/// A request holds its included files in memory while it is sent.
pub(crate) const MAX_REQUEST_BYTES: usize = 256 << 20;

pub(crate) struct Budget {
    pub cancel: CancellationToken,
    /// By when the running script has to end.
    pub deadline: Cell<Option<Instant>>,
    limit: usize,
    remaining: Cell<usize>,
    exhausted: Cell<bool>,
}

impl Default for Budget {
    fn default() -> Self {
        Self::for_request(&CancellationToken::new())
    }
}

impl Budget {
    pub fn new(cancel: &CancellationToken) -> Self {
        Self::with_limit(cancel, MAX_BYTES)
    }

    pub fn for_request(cancel: &CancellationToken) -> Self {
        Self::with_limit(cancel, MAX_REQUEST_BYTES)
    }

    fn with_limit(cancel: &CancellationToken, limit: usize) -> Self {
        Self {
            cancel: cancel.clone(),
            deadline: Cell::new(None),
            limit,
            remaining: Cell::new(limit),
            exhausted: Cell::new(false),
        }
    }

    /// Runs `work`, whose memory is freed when it returns.
    pub fn temporary<T>(&self, work: impl FnOnce() -> T) -> T {
        let before = self.remaining.get();
        let result = work();
        self.remaining.set(before);
        result
    }

    pub fn active(&self) -> bool {
        !self.exhausted.get() && !self.cancel.is_cancelled() && !self.is_late()
    }

    fn is_late(&self) -> bool {
        self.deadline
            .get()
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    pub fn check(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        if self.is_late() {
            return Err(Error::invalid("pre-request script: timed out after 500 ms"));
        }
        if self.exhausted.get() {
            return Err(Error::invalid(format!(
                "the request is too large: more than {} MB",
                self.limit >> 20
            )));
        }
        Ok(())
    }

    pub fn charge(&self, bytes: usize) -> bool {
        if !self.active() {
            return false;
        }
        if let Some(left) = self.remaining.get().checked_sub(bytes) {
            self.remaining.set(left);
            true
        } else {
            self.exhausted.set(true);
            false
        }
    }

    pub fn release(&self, bytes: usize) {
        self.remaining
            .set(self.remaining.get().saturating_add(bytes).min(self.limit));
    }

    pub fn read(&self, path: &Path) -> Result<Vec<u8>> {
        self.read_limited(path, u64::MAX)
    }

    pub fn read_limited(&self, path: &Path, limit: u64) -> Result<Vec<u8>> {
        self.check()?;
        let error = |error| Error::not_found(format!("cannot read {}: {error}", path.display()));
        let metadata = path.metadata().map_err(error)?;
        if !metadata.is_file() {
            return Err(Error::invalid(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        let check_size = |size| {
            if size > limit {
                return Err(Error::invalid(format!(
                    "{} is too large to open ({} MiB)",
                    path.display(),
                    size / (1024 * 1024)
                )));
            }
            Ok(())
        };
        check_size(metadata.len())?;
        if metadata.len() > self.remaining.get() as u64 {
            self.exhausted.set(true);
            self.check()?;
        }
        let mut file = std::fs::File::open(path).map_err(error)?;
        let mut contents = Vec::new();
        let mut buffer = [0; 32768];
        loop {
            self.check()?;
            let length = file.read(&mut buffer).map_err(error)?;
            if !self.charge(length) {
                self.check()?;
            }
            if length == 0 {
                return Ok(contents);
            }
            check_size(contents.len() as u64 + length as u64)?;
            contents.extend_from_slice(&buffer[..length]);
        }
    }
}

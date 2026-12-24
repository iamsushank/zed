//! Shelves put uncommitted changes aside: they are stored outside of the project and removed from
//! the working copy, to be applied again later.

mod disk;
mod git;
mod patch;
mod repository;
mod store;

pub use git::Git;
pub use repository::{Checkpoint, SetAsideFile, ShelfRepository, ShelveOutcome, UnshelveOutcome};
pub use store::{ChangeKind, Shelf, ShelfList, ShelfSide, ShelfStore, ShelvedFile};

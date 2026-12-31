//! Shelves put uncommitted changes aside: they are stored outside of the project and removed from
//! the working copy, to be applied again later.

mod disk;
mod git;
mod patch;
mod project_shelf;
mod repository;
mod store;

pub use git::Git;
pub use project_shelf::{
    ShelfEvents, ShelvesChanged, change_store, events, import, init, patch, shelve, store_of,
    unshelve, unsupported_reason,
};
pub use repository::{Checkpoint, SetAsideFile, ShelfRepository, ShelveOutcome, UnshelveOutcome};
pub use store::{ChangeKind, Shelf, ShelfList, ShelfSide, ShelfStore, ShelvedFile};

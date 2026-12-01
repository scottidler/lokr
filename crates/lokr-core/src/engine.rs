//! The archive engine over sevenz-rust2: open with a password, list, stream-hash entries, the
//! archive policy, append a batch as one solid block with raw copy of existing blocks, replace
//! entries, and the inventory gate, all behind an atomic, locked write; plus extract, the
//! selective `get`, the checkout write-back, the merge of one archive into another, the
//! removal of selected entries, the renaming of entries without a decode, and the re-encryption of
//! an archive under a new password.

mod add;
mod crypto;
mod error;
mod extract;
mod get;
mod hooks;
mod inventory;
mod lock;
mod merge;
mod protection;
mod rekey;
mod remove;
mod rename;
mod source;
mod staging;
mod stamp;
mod write;
mod write_back;

pub use add::{AddAction, AddReport, AddedItem, ClashRule, add, add_and_then};
pub use crypto::{ArchiveKey, KDF_NUM_CYCLES_POWER, forget_derived_key};
pub use error::{EngineError, PolicyViolation, SpecProblem, Unmergeable};
pub use extract::{Extracted, extract};
pub use get::{GetReport, Placement, get};
pub use hooks::{ExtractHooks, FreeSpaceHook, NameHook, PathHook, RekeyHooks, WriteHooks};
pub use inventory::{Crc32Display, InventoryMismatch};
pub use lock::{LockDir, lock_order, with_archive_lock, with_two_archive_locks};
pub use merge::{MergeAction, MergeItem, MergeReport, SrcOutcome, merge};
pub use protection::{Protection, check_block_password, protection};
pub use rekey::{RekeyKeys, RekeyReport, rekey};
pub use remove::{RemoveReport, remove};
pub use rename::{RenamePlan, RenameReport, rename};
pub use source::{
    EntryInfo, EntryKind, HashedEntries, OpenArchive, check_policy, header_is_encrypted, open, open_accepted,
};
pub use stamp::ArchiveStamp;
pub use write::{EntryMeta, EntrySource, NewEntry, Publish, WriteReport, WriteSpec, write};
pub use write_back::{Prune, WriteBackAction, WriteBackFile, WriteBackItem, WriteBackReport, write_back};

#[cfg(test)]
mod tests;

//! Exclusion lists whose lines can hold on some devices only: a line per pattern, with a condition
//! before it (`android: videos/`) or before an indented block. The syntax is in this crate's
//! README. It says nothing about what a pattern means: each app matches them its own way
//! (Pinohub Sync as gitignore, Fixplor's index as names and paths). There is no other
//! implementation of the syntax; a screen asks the app's Rust.
//!
//! - [`resolve`]: the patterns for one device. What cannot be told (the device's name is not known,
//!   a word of a later version) leaves out more, never less.
//! - [`check`]: the mistakes of a list, by line, to show before it is saved.
//! - [`rules`], [`add`], [`append`], [`take`], [`remove`]: reading and editing a list line by line.
//! - [`split_off`], [`put_block`]: the lines of one condition kept apart from the list.

mod condition;
mod edit;
mod lines;

pub use condition::{Condition, Device, Platform, Term};
pub use edit::{add, append, put_block, remove, split_off, take};

pub use lines::{
    check, conditions, has_conditions, resolve, rules, Issue, Problem, Resolved, Rule,
};

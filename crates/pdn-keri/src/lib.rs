//! The rules ADR-0017 sets on top of KERI, over [`kerita`]: role statements, the rules over an
//! identity's establishment events, and drafts that pass them — with no I/O, no clock, no
//! randomness and no secret key. Specs: `pod-docs/openspec/specs/components/mee-pdn/pdn-keri/`.

// The product build reaches no file, clock or randomness of std.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod changes;
pub mod draft;
pub mod establishment;
pub mod roles;
mod rules;
pub mod state;

pub use rules::Rule;

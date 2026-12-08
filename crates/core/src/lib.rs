//! Proofboard core: the CRDT document and the sync protocol.
//!
//! The same code runs natively on the server and as WebAssembly in every
//! browser, so all replicas apply operations with exactly the same rules.
//!
//! A board is a set of elements (pen strokes and LaTeX text boxes). Each
//! element has last-writer-wins registers for its position and visibility,
//! and each text box holds an RGA sequence CRDT for its characters. Every
//! change is an [`Op`]; replicas that have applied the same set of ops are
//! in the same state, whatever order the ops arrived in.

pub mod doc;
pub mod ids;
pub mod protocol;
pub mod rga;
pub mod stroke;

pub use doc::{Doc, Element, ElementKind, Lww, Op, OpKind, Snapshot};
pub use ids::{Id, VersionVector};
pub use protocol::{decode, encode, ClientMsg, Presence, ServerMsg};
pub use rga::Rga;

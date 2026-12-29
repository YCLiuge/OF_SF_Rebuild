//! One pinned RemoteLink v2 neighbour per worker. Discover logical nodes only.

mod graph;
pub mod ipc;
mod kcp;
pub mod policy;
mod protocol;
mod wire;
mod worker;

pub use worker::run;

//! One outbound RemoteLink v2 endpoint per isolated worker. No discovery or routing.

pub mod ipc;
mod kcp;
pub mod policy;
mod protocol;
mod wire;
mod worker;

pub use worker::run;

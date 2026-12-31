//! Synchronous remote-client building blocks; profile routing is added separately.
pub mod attachment;
pub mod client;
pub mod command;
pub mod config;
pub mod credentials;
pub(crate) mod directory;
mod doctor;
pub mod export;
pub mod https;
pub mod pending;
pub mod protocol;
pub mod signing;

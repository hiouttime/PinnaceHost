//! Pure wire protocol and shared domain logic of Pinnace v1, sitting between `pinnace-core` and both
//! `pinnace-host-common` and client session layers. Enabling the `uniffi` feature exposes the codec types directly to
//! `pinnace-ffi` without duplicating definitions.

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

pub mod agents;
pub mod cloudflare;
pub mod codec;
pub mod files;
pub mod nat;
pub mod rate;
pub mod trust;
pub mod video;

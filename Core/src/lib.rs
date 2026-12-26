//! The shared core of the Pinnace protocol, version 1. The wire spec is `../Protocol/v1.md`; this crate follows it
//! section by section.

#![forbid(unsafe_code)]

pub mod cloudflare;
pub mod identity;
mod interfaces;
pub mod mlkem768;
pub mod path;
pub mod tailnet;
pub mod tls;
pub mod transport;
pub mod wire;

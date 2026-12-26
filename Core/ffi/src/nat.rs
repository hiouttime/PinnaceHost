//! Thin UniFFI wrapper over `pinnace_protocol::nat`, entering the shared Tokio runtime.

pub use pinnace_protocol::nat::{NatKind, NatReport};

use crate::{PinnaceError, on_runtime};

/// Maps the NAT with the public STUN servers, in a few seconds at most.
#[uniffi::export]
pub async fn probe_nat() -> Result<NatReport, PinnaceError> {
    Ok(on_runtime(pinnace_protocol::nat::probe_nat()).await?)
}

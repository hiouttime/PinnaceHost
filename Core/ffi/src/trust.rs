//! The password check a host written in Swift or Kotlin brings to pairing (`pinnace_protocol::trust`).

use std::sync::Arc;
use std::time::Duration;

pub use pinnace_protocol::trust::PairingWindow;

/// Whether a password is the host's user's login password, checked as the login window checks it, so every wrong one
/// counts toward locking the account.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait LoginPassword: Send + Sync {
    async fn is_right(&self, password: String) -> bool;
}

pub(crate) struct ForeignLoginPassword(pub(crate) Arc<dyn LoginPassword>);

#[async_trait::async_trait]
impl pinnace_protocol::trust::LoginPassword for ForeignLoginPassword {
    async fn is_right(&self, password: String) -> bool {
        self.0.is_right(password).await
    }
}

/// How long each code shows, unless an attempt uses it up first.
#[uniffi::export]
pub fn pairing_code_interval() -> Duration {
    pinnace_protocol::trust::pairing_code_interval()
}

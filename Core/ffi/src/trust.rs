//! Thin UniFFI wrapper over `pinnace_protocol::trust`, bridging foreign `LoginPassword` callbacks and entering the
//! shared Tokio runtime.

use std::sync::Arc;
use std::time::Duration;

use pinnace_protocol::codec::{AuthenticationFailure, ClientInfo, UnlockFailure};
pub use pinnace_protocol::trust::{CodeAttempt, PairingWindow};

use crate::on_runtime;

/// Whether a password is the host's user's login password, checked as the login window checks it, so every wrong one
/// counts toward locking the account.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait LoginPassword: Send + Sync {
    async fn is_right(&self, password: String) -> bool;
}

struct ForeignLoginPassword(Arc<dyn LoginPassword>);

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

/// One host's pairing window and password checks.
#[derive(uniffi::Object)]
pub struct PairingGate(Arc<pinnace_protocol::trust::PairingGate>);

#[uniffi::export]
impl PairingGate {
    #[uniffi::constructor]
    pub fn new(login: Arc<dyn LoginPassword>) -> Arc<Self> {
        Arc::new(PairingGate(pinnace_protocol::trust::PairingGate::new(Arc::new(ForeignLoginPassword(login)))))
    }

    pub fn open(&self) {
        self.0.open();
    }

    pub fn close(&self) {
        self.0.close();
    }

    pub fn window(&self) -> Option<PairingWindow> {
        self.0.window()
    }

    pub fn request_code(&self, client: ClientInfo) -> Option<AuthenticationFailure> {
        self.0.request_code(client)
    }

    pub fn begin_code_attempt(&self, owner: String) -> CodeAttempt {
        self.0.begin_code_attempt(owner)
    }

    pub fn code_attempt_failed(&self, owner: String) -> bool {
        self.0.code_attempt_failed(owner)
    }

    pub fn code_attempt_passed(&self, owner: String) -> bool {
        self.0.code_attempt_passed(owner)
    }

    pub fn password_abandoned(&self) {
        self.0.password_abandoned();
    }

    pub async fn check_password(&self, password: String, paired: bool) -> Option<AuthenticationFailure> {
        on_runtime(self.0.check_password(password, paired)).await
    }

    pub async fn check_unlock(&self, key: String, password: String) -> Option<UnlockFailure> {
        on_runtime(self.0.check_unlock(key, password)).await
    }
}

//! A host that is played rather than reached: for the apps' made-up devices, and for tests.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc::UnboundedSender;

use crate::RUNTIME;
use crate::client::ClientError;
use crate::client::relay::{Command, RelayClient, RelayNews};
use crate::codec::{
    AdmissionRequest, AdmissionResponse, Blob, CodeRejection, ControlRequest, ControlResponse, HostCodeExchange, HostUser,
    answer_code_exchange,
};

const CLIENT_KEY: &str = "scripted-client";

/// What plays the host.
#[uniffi::export(with_foreign)]
pub trait HostScript: Send + Sync {
    /// The device asks something of the host, in the order it did.
    fn heard(&self, request: ControlRequest);
}

/// The host's side of a relay that goes nowhere.
#[derive(uniffi::Object)]
pub struct ScriptedHost {
    relay: Arc<RelayClient>,
    control: UnboundedSender<Result<ControlResponse, ClientError>>,
    blobs: UnboundedSender<Blob>,
}

#[uniffi::export]
impl ScriptedHost {
    /// A host that presents `key`, and pairs by `code` with a device that asks it to, `user`'s password next. What the
    /// device sends otherwise goes to `script`.
    #[uniffi::constructor]
    pub fn new(key: String, code: String, user: HostUser, script: Arc<dyn HostScript>) -> Arc<Self> {
        let (relay, mut inbox, control, blobs) = RelayClient::scripted(key.clone(), CLIENT_KEY.into());
        let host = Arc::new(ScriptedHost { relay, control: control.clone(), blobs });
        RUNTIME.spawn(async move {
            let exchange = Mutex::new(None);
            while let Some(command) = inbox.recv().await {
                match command {
                    Command::Request(ControlRequest::Admission(step)) => match pair(&step, &key, &code, &user, &exchange) {
                        Some(replies) => replies.into_iter().for_each(|reply| {
                            let _ = control.send(Ok(ControlResponse::Admission(reply)));
                        }),
                        None => script.heard(ControlRequest::Admission(step)),
                    },
                    Command::Request(request) => script.heard(request),
                    Command::Follow(news) => {
                        let _ = news.send(RelayNews::Ready);
                    }
                    Command::Fail(error) => {
                        let _ = control.send(Err(error));
                        return;
                    }
                    _ => {}
                }
            }
        });
        host
    }

    /// The device's end, for `SessionDial`.
    pub fn relay(&self) -> Arc<RelayClient> {
        self.relay.clone()
    }

    pub fn say(&self, response: ControlResponse) {
        let _ = self.control.send(Ok(response));
    }

    pub fn show(&self, blob: Blob) {
        let _ = self.blobs.send(blob);
    }

    /// Ends the connection for the reason given.
    pub fn fail(&self, error: ClientError) {
        let _ = self.control.send(Err(error));
    }
}

/// Answers a step of pairing up to the password, which is the script's to check.
fn pair(
    step: &AdmissionRequest,
    key: &str,
    code: &str,
    user: &HostUser,
    exchange: &Mutex<Option<Arc<HostCodeExchange>>>,
) -> Option<Vec<AdmissionResponse>> {
    let mut exchange = exchange.lock().unwrap();
    Some(match step {
        AdmissionRequest::RequestPairing {} => vec![AdmissionResponse::PairingRequired {}],
        AdmissionRequest::RequestCode { .. } => vec![AdmissionResponse::EnterCode {}],
        AdmissionRequest::CodeExchange { message } => {
            *exchange = answer_code_exchange(code.into(), CLIENT_KEY.into(), key.into(), message.clone());
            vec![AdmissionResponse::CodeExchange { message: exchange.as_ref()?.message() }]
        }
        AdmissionRequest::CodeConfirm { confirmation } => match exchange.take()?.confirm(confirmation.clone()) {
            Some(confirmation) => {
                vec![AdmissionResponse::CodeConfirm { confirmation }, AdmissionResponse::PasswordRequired { user: user.clone() }]
            }
            None => vec![AdmissionResponse::CodeRejected { reason: CodeRejection::Wrong }],
        },
        AdmissionRequest::Authenticate { .. } => return None,
    })
}

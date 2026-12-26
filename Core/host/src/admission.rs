//! Walks one connection through admission and pairing up to `hello` (section 6), without doing any of the sending:
//! each request comes back as the `Step` the session takes. A device the host approved before is let in at once; any
//! other pairs while the window is open, by typing the code the host shows, then giving the login password.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use pinnace_protocol::codec::{
    AuthenticationFailure, ClientInfo, CodeRejection, ControlRequest, ControlResponse, HostCodeExchange,
    answer_code_exchange, device_name,
};
use pinnace_protocol::trust::CodeAttempt;

use crate::Trust;

/// How long a host waits for a connection to be let in.
pub const ADMISSION_TIMEOUT: Duration = Duration::from_secs(300);
/// How long a refusal gets to go out before the host closes the connection anyway: the core may drop frames it hasn't
/// written when it is closed.
pub const CLOSING_TIMEOUT: Duration = Duration::from_secs(5);

/// What the session does for a request, or for the end of a password check.
pub enum Step {
    /// Sends this, and waits for the next request.
    Send(ControlResponse),
    /// Sends this, the host's `codeConfirm`, then `passwordRequired`, naming whose password the host takes.
    AskPassword(ControlResponse),
    /// Checks the password the device gave, off the session's task, and hands the result to `Admission::checked`.
    Check(Pin<Box<dyn Future<Output = Option<AuthenticationFailure>> + Send>>),
    /// Sends `authenticationFailed` for this reason, and closes the connection after `CLOSING_TIMEOUT` at the latest.
    Refuse(AuthenticationFailure),
    /// Says `hello`: from here on the device may send the requests of a session, and no longer counts toward the limits
    /// on connections not let in.
    LetIn,
    /// A request out of turn, logged already: the connection ends.
    Violation,
}

pub struct Admission {
    trust: Arc<Trust>,
    /// The connection's number, which its code attempts are counted by.
    id: u64,
    host_key: String,
    peer_key: String,
    /// The client's address, for the log.
    source: String,
    state: State,
}

#[derive(Clone)]
enum State {
    /// `pairingRequired` went out; waiting for `requestCode`.
    PairingOffered,
    /// `enterCode` or `codeRejected` went out; waiting for the `codeExchange` of an attempt.
    AwaitingCode,
    /// The host's `codeExchange` went out; waiting for `codeConfirm`.
    CheckingCode(Arc<HostCodeExchange>),
    /// `passwordRequired` went out after the typed code passed; waiting for `authenticate`.
    AwaitingPassword,
    CheckingPassword,
    /// A refusal went out: nothing more is heard.
    Refused,
    Admitted,
}

impl Admission {
    /// Greets connection `id` from the device `peer_key`: let in if approved, offered pairing if the window is open,
    /// else turned away before anything shows at the host.
    pub fn begin(trust: Arc<Trust>, id: u64, host_key: String, peer_key: String, source: String) -> (Self, Step) {
        let mut admission = Admission { trust, id, host_key, peer_key, source, state: State::Refused };
        let step = if admission.trust.is_approved(&admission.peer_key) {
            admission.let_in()
        } else {
            admission.offer_pairing()
        };
        (admission, step)
    }

    pub fn admitted(&self) -> bool {
        matches!(self.state, State::Admitted)
    }

    /// The next request of the exchange, before the device is let in; once it is, only `requestPairing` comes here.
    pub fn handle(&mut self, request: ControlRequest) -> Step {
        match (self.state.clone(), request) {
            (State::PairingOffered, ControlRequest::RequestCode { client }) if is_own_name(&client) => {
                self.offer_code(&client)
            }
            (State::AwaitingCode, ControlRequest::CodeExchange { message }) => self.begin_code_attempt(message),
            (State::CheckingCode(exchange), ControlRequest::CodeConfirm { confirmation }) => {
                self.confirm_code(&exchange, confirmation)
            }
            (State::AwaitingPassword, ControlRequest::Authenticate { password, client }) if is_own_name(&client) => {
                self.check_password(password, client)
            }
            // A device that doesn't know this host's key anymore asks to pair though the host knows it, which needs
            // the window too.
            (State::Admitted, ControlRequest::RequestPairing {}) => self.offer_pairing(),
            (_, request) => {
                log::error!("Protocol violation from client {}: {} out of turn", self.id, request_name(&request));
                Step::Violation
            }
        }
    }

    /// The password check `Step::Check` started came back.
    pub fn checked(&mut self, failure: Option<AuthenticationFailure>) -> Step {
        match failure {
            None => {
                log::info!("Client {} is paired", self.id);
                self.let_in()
            }
            Some(AuthenticationFailure::WrongPassword) => {
                self.state = State::AwaitingPassword;
                Step::Send(ControlResponse::PasswordRejected {})
            }
            Some(failure) => {
                self.trust.password_abandoned();
                self.refuse(failure)
            }
        }
    }

    /// Ends a pairing still going, as its window closed. A device whose password is being checked already finishes.
    pub fn window_closed(&mut self) -> Option<Step> {
        match self.state {
            State::PairingOffered | State::AwaitingCode | State::CheckingCode(_) | State::AwaitingPassword => {
                Some(self.refuse(AuthenticationFailure::PairingClosed))
            }
            _ => None,
        }
    }

    /// The connection ended: an attempt at the code given up halfway uses its code up like a wrong one, and the host
    /// shows the codes again if the device whose code passed never gave the password.
    pub fn gone(&self) {
        match self.state {
            State::CheckingCode(_) => {
                log::info!("Client {} went away before confirming its code", self.id);
                self.trust.code_attempt_failed(self.id);
            }
            State::AwaitingPassword => self.trust.password_abandoned(),
            _ => {}
        }
    }

    fn let_in(&mut self) -> Step {
        self.state = State::Admitted;
        Step::LetIn
    }

    fn refuse(&mut self, reason: AuthenticationFailure) -> Step {
        self.state = State::Refused;
        Step::Refuse(reason)
    }

    fn offer_pairing(&mut self) -> Step {
        if self.trust.window().is_none() {
            return self.refuse(AuthenticationFailure::PairingClosed);
        }
        self.state = State::PairingOffered;
        Step::Send(ControlResponse::PairingRequired {})
    }

    fn offer_code(&mut self, client: &ClientInfo) -> Step {
        log::info!("Client {} typing a code as {} from {}", self.id, client.name, self.source);
        if let Some(failure) = self.trust.request_code(client) {
            return self.refuse(failure);
        }
        self.state = State::AwaitingCode;
        Step::Send(ControlResponse::EnterCode {})
    }

    /// Starts an attempt: the host picks the code to check, which the attempt uses up, and answers with its own message
    /// of the exchange.
    fn begin_code_attempt(&mut self, client_message: Vec<u8>) -> Step {
        let code = match self.trust.begin_code_attempt(self.id) {
            CodeAttempt::Check { code } => code,
            CodeAttempt::TooSoon => {
                return Step::Send(ControlResponse::CodeRejected { reason: CodeRejection::TooSoon });
            }
            CodeAttempt::Closed => return self.refuse(AuthenticationFailure::PairingClosed),
            CodeAttempt::Exhausted => return self.refuse(AuthenticationFailure::CodesUsedUp),
        };
        let Some(exchange) = answer_code_exchange(code, self.peer_key.clone(), self.host_key.clone(), client_message) else {
            return self.fail_code_attempt("its message of the exchange is malformed");
        };
        let message = exchange.message();
        self.state = State::CheckingCode(exchange);
        Step::Send(ControlResponse::CodeExchange { message })
    }

    /// The client's confirmation, which is right only if its person typed the code.
    fn confirm_code(&mut self, exchange: &HostCodeExchange, client_confirmation: Vec<u8>) -> Step {
        let Some(confirmation) = exchange.confirm(client_confirmation) else {
            return self.fail_code_attempt("another code was typed");
        };
        // The host's confirmation goes out only if this is still the attempt the host is running: one that ran out of
        // time was counted as failed, and its code may not let anyone in.
        if !self.trust.code_attempt_passed(self.id) {
            return self.refuse(AuthenticationFailure::Denied);
        }
        log::info!("Client {} typed the right code", self.id);
        self.state = State::AwaitingPassword;
        Step::AskPassword(ControlResponse::CodeConfirm { confirmation })
    }

    /// The attempt didn't pass: its code is used up, and the device may try the next one, unless that was the last.
    fn fail_code_attempt(&mut self, why: &str) -> Step {
        log::info!("Client {} failed its code attempt: {why}", self.id);
        if self.trust.code_attempt_failed(self.id) {
            return self.refuse(AuthenticationFailure::CodesUsedUp);
        }
        self.state = State::AwaitingCode;
        Step::Send(ControlResponse::CodeRejected { reason: CodeRejection::Wrong })
    }

    fn check_password(&mut self, password: String, client: ClientInfo) -> Step {
        log::info!("Client {} gave the password as {} from {}", self.id, client.name, self.source);
        self.state = State::CheckingPassword;
        let (trust, key) = (Arc::clone(&self.trust), self.peer_key.clone());
        Step::Check(Box::pin(async move { trust.admit(&key, &client, password).await }))
    }
}

/// A device names itself as `device_name` would: anything else is a violation.
fn is_own_name(client: &ClientInfo) -> bool {
    device_name(client.name.clone()) == client.name
}

/// The request's case, for the log: never its fields, as an `authenticate` or an `unlock` carries a password, which is
/// not even formatted.
pub fn request_name(request: &ControlRequest) -> String {
    match request {
        ControlRequest::Authenticate { .. } => return "Authenticate".to_owned(),
        ControlRequest::Unlock { .. } => return "Unlock".to_owned(),
        _ => {}
    }
    format!("{request:?}").split([' ', '(', '{']).next().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use pinnace_protocol::codec::{ClientCodeExchange, CodeEnd, DeviceKind};
    use pinnace_protocol::trust::LoginPassword;

    use super::*;
    use crate::Vault;

    const HOST: &str = "host-key";
    const PHONE: &str = "phone-key";

    #[derive(Default)]
    struct Memory(Mutex<HashMap<String, Vec<u8>>>);

    impl Vault for Memory {
        fn read(&self, name: &str) -> Option<Vec<u8>> {
            self.0.lock().unwrap().get(name).cloned()
        }

        fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
            self.0.lock().unwrap().insert(name.to_owned(), bytes.to_vec());
            Ok(())
        }
    }

    struct Password;

    #[async_trait::async_trait]
    impl LoginPassword for Password {
        async fn is_right(&self, password: String) -> bool {
            password == "right"
        }
    }

    fn trust() -> Arc<Trust> {
        Trust::load(Arc::new(Memory::default()), Arc::new(Password))
    }

    fn client() -> ClientInfo {
        ClientInfo { name: "Phone".into(), kind: DeviceKind::Android }
    }

    fn begin(trust: &Arc<Trust>) -> (Admission, Step) {
        Admission::begin(Arc::clone(trust), 1, HOST.into(), PHONE.into(), "10.0.0.2".into())
    }

    /// Types `code` as the phone would, and returns the step after its confirmation.
    fn type_code(admission: &mut Admission, code: &str) -> Step {
        let (exchange, message) = ClientCodeExchange::start(code, PHONE, HOST);
        let Step::Send(ControlResponse::CodeExchange { message }) =
            admission.handle(ControlRequest::CodeExchange { message })
        else {
            panic!("no message of the exchange");
        };
        let key = exchange.finish(&message).unwrap();
        let step = admission.handle(ControlRequest::CodeConfirm { confirmation: key.confirmation(CodeEnd::Client) });
        if let Step::AskPassword(ControlResponse::CodeConfirm { confirmation }) = &step {
            assert!(key.confirms(CodeEnd::Host, confirmation));
        }
        step
    }

    async fn check(admission: &mut Admission, password: &str) -> Step {
        let Step::Check(checking) =
            admission.handle(ControlRequest::Authenticate { password: password.into(), client: client() })
        else {
            panic!("no password check");
        };
        admission.checked(checking.await)
    }

    #[test]
    fn a_stranger_is_turned_away_while_the_window_is_closed() {
        let (_, step) = begin(&trust());
        assert!(matches!(step, Step::Refuse(AuthenticationFailure::PairingClosed)));
    }

    #[tokio::test]
    async fn the_right_code_and_password_pair_a_phone() {
        let trust = trust();
        trust.open_pairing_window();
        let (mut admission, step) = begin(&trust);
        assert!(matches!(step, Step::Send(ControlResponse::PairingRequired {})));
        let step = admission.handle(ControlRequest::RequestCode { client: client() });
        assert!(matches!(step, Step::Send(ControlResponse::EnterCode {})));
        let code = trust.window().unwrap().code;
        assert!(matches!(type_code(&mut admission, &code), Step::AskPassword(_)));
        assert!(matches!(check(&mut admission, "wrong").await, Step::Send(ControlResponse::PasswordRejected {})));
        assert!(matches!(check(&mut admission, "right").await, Step::LetIn));
        assert!(admission.admitted() && trust.is_approved(PHONE) && trust.window().is_none());
        let (_, step) = begin(&trust);
        assert!(matches!(step, Step::LetIn));
    }

    #[test]
    fn a_wrong_code_uses_it_up() {
        let trust = trust();
        trust.open_pairing_window();
        let (mut admission, _) = begin(&trust);
        admission.handle(ControlRequest::RequestCode { client: client() });
        let code = trust.window().unwrap().code;
        let other = if code == "000000" { "000001" } else { "000000" };
        let step = type_code(&mut admission, other);
        assert!(matches!(step, Step::Send(ControlResponse::CodeRejected { reason: CodeRejection::Wrong })));
        assert_ne!(trust.window().unwrap().code, code);
        let next = trust.window().unwrap().code;
        // Attempts start a second apart.
        std::thread::sleep(Duration::from_millis(1100));
        assert!(matches!(type_code(&mut admission, &next), Step::AskPassword(_)));
    }

    #[test]
    fn closing_the_window_ends_a_pairing() {
        let trust = trust();
        trust.open_pairing_window();
        let (mut admission, _) = begin(&trust);
        trust.close_pairing_window();
        assert!(matches!(admission.window_closed(), Some(Step::Refuse(AuthenticationFailure::PairingClosed))));
        assert!(matches!(admission.handle(ControlRequest::RequestPairing {}), Step::Violation));
    }

    #[test]
    fn a_password_before_the_code_is_a_violation() {
        let trust = trust();
        trust.open_pairing_window();
        let (mut admission, _) = begin(&trust);
        let step = admission.handle(ControlRequest::Authenticate { password: "right".into(), client: client() });
        assert!(matches!(step, Step::Violation));
    }

    #[test]
    fn names_leave_out_the_fields() {
        let authenticate = ControlRequest::Authenticate { password: "secret".into(), client: client() };
        assert_eq!(request_name(&authenticate), "Authenticate");
        assert_eq!(request_name(&ControlRequest::Text("typed".into())), "Text");
        assert_eq!(request_name(&ControlRequest::RequestPairing {}), "RequestPairing");
    }
}

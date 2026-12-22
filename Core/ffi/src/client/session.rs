//! The phone's way into a session over a relay: the host's first word, pairing by the code the host shows, the
//! password, and the session's start. The apps ask their person through `Admitter` and keep the rest of the session:
//! choosing to watch or take over, and what to do with each message from `sessionReady` on.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use ring::rand::SystemRandom;

use super::ClientError;
use super::relay::RelayClient;
use crate::codec::{
    AudioCodec, ClientInfo, CodeRejection, ControlRequest, ControlResponse, DisplaySize, HostFeature, HostInfo, Integer,
    MacUser, NONCE_LEN, PasskeyRole, ROUNDS, SessionOptions, SessionRole, VideoCodec, device_name, passkey_bit,
    passkey_commitment, passkey_opens,
};

/// Codes this app has revealed bits of, in any connection, which it won't use again.
static TRIED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// What being let in asks the person.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PairingPrompt {
    /// Type the code the host shows; answered with `Code`. `issue` says why the last one didn't do, if one didn't.
    EnterCode { issue: Option<CodeIssue> },
    /// Type the login password of `user`, the host's; answered with `Password`. `wrong` once the host turned one down,
    /// the saved one included.
    Password { user: MacUser, wrong: bool },
}

/// Why the code typed last didn't go through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CodeIssue {
    /// Not six digits, mistyped, or changed at the host before it was checked. The host shows a new one.
    Wrong,
    /// The host takes one code a second.
    TooSoon,
    /// Already tried, so it isn't safe to try again; the host shows a new one.
    AlreadyTried,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PairingAnswer {
    Code { code: String },
    Password { password: String },
    Cancel,
}

/// The app's part in being let in.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait Admitter: Send + Sync {
    /// Whether `key` is a host's this device already trusts, saved from an earlier pairing or on its account.
    fn knows_host(&self, key: String) -> bool;
    /// Asks the person `prompt`. Dropped when the host ends the pairing first, which cancels the foreign task asking.
    async fn ask(&self, prompt: PairingPrompt) -> PairingAnswer;
}

/// What being let in came to.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Admission {
    /// What the host said about itself in `hello`.
    pub host: HostInfo,
    /// The host's key when this connection paired with it: what to know it by next time. None without pairing, as for
    /// a host this device already knew, since a key merely presented proves nothing.
    pub paired_host_key: Option<String>,
    /// The password the person typed in this connection, once the host took it: what to unlock it with next time.
    pub accepted_password: Option<String>,
}

/// What `sessionReady` said: the display the host made, and the codecs it chose.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct SessionStart {
    pub display: DisplaySize,
    pub video_codec: VideoCodec,
    pub audio_codec: AudioCodec,
}

#[uniffi::export]
impl RelayClient {
    /// Waits for the host's first word and answers what it asks until it lets this device in: the password of the
    /// host's user, `password` first when one is saved, and pairing by the code the host shows when this device doesn't
    /// know the key it presented. Without `may_pair`, as for a connection the person didn't ask for, a host this device
    /// doesn't know ends it as `PairingUnverified` before the host is asked for a code.
    ///
    /// `password` goes only to a host this device knows, or one that proved in this connection that it shows the code
    /// the person typed. The app cancelling its task doesn't end this: `close` does.
    pub async fn admit(
        &self,
        client: ClientInfo,
        password: Option<String>,
        may_pair: bool,
        admitter: Arc<dyn Admitter>,
    ) -> Result<Admission, ClientError> {
        admit(self, admitter.as_ref(), client, password, may_pair, self.client_key()).await
    }

    /// Asks the host, once it let this device in, to make the display, and waits until it has: input and reports go
    /// out from then on. Then asks for the menu bar and the Touch Bar when `features`, the host's, include them, whose
    /// answers come through `receive_control` with every message after.
    pub async fn begin_session(
        &self,
        options: SessionOptions,
        role: SessionRole,
        features: Vec<HostFeature>,
    ) -> Result<SessionStart, ClientError> {
        self.send_request(ControlRequest::BeginSession { options, role });
        let (display, video_codec, audio_codec) = match self.receive_control().await? {
            ControlResponse::SessionReady { display, video_codec, audio_codec } => (display, video_codec, audio_codec),
            ControlResponse::SessionFailed { failure } => return Err(ClientError::HostFailed { failure }),
            _ => return Err(unexpected()),
        };
        self.mark_session_ready();
        if features.contains(&HostFeature::MenuBar) {
            self.send_request(ControlRequest::FetchMenuBar {});
        }
        if features.contains(&HostFeature::TouchBar) {
            self.send_request(ControlRequest::FetchTouchBar {});
        }
        Ok(SessionStart { display, video_codec, audio_codec })
    }
}

/// The control channel as admission uses it: the relay, or a scripted host in tests.
trait Control: Sync {
    fn send(&self, request: ControlRequest);
    /// The host's next message, or why none comes. Losing nothing when dropped unfinished, as a question to the person
    /// that ends first drops it.
    fn next_reply(&self) -> impl Future<Output = Result<ControlResponse, ClientError>> + Send;
    /// The key the host presented, once connected.
    fn peer_key(&self) -> Option<String>;
}

impl Control for RelayClient {
    fn send(&self, request: ControlRequest) {
        self.send_request(request);
    }

    fn next_reply(&self) -> impl Future<Output = Result<ControlResponse, ClientError>> + Send {
        self.receive_control()
    }

    fn peer_key(&self) -> Option<String> {
        self.host_key()
    }
}

async fn admit(
    control: &impl Control,
    admitter: &dyn Admitter,
    client: ClientInfo,
    password: Option<String>,
    may_pair: bool,
    own_key: String,
) -> Result<Admission, ClientError> {
    let first = control.next_reply().await?;
    let host_key = control.peer_key().ok_or_else(|| ClientError::ProtocolViolation { detail: "The host presented no key".into() })?;
    let known = admitter.knows_host(host_key.clone());
    let mut admitting = Admitting {
        control,
        admitter,
        client: ClientInfo { name: device_name(client.name), kind: client.kind },
        password,
        own_key,
        host_key,
        paired: false,
        accepted: None,
    };
    let greeting = match first {
        ControlResponse::Hello { .. } if known => first,
        ControlResponse::PasswordRequired { user } if known => admitting.give_password(user, false).await?,
        ControlResponse::Hello { .. } | ControlResponse::PasswordRequired { .. } | ControlResponse::PairingRequired {}
            if !may_pair =>
        {
            return Err(ClientError::PairingUnverified);
        }
        ControlResponse::Hello { .. } | ControlResponse::PasswordRequired { .. } => {
            // The host knows this device, or shares its account, but this device can't tell it from one posing as it.
            control.send(ControlRequest::RequestPairing {});
            // Anything else is why not, as a closed pairing window.
            match control.next_reply().await? {
                ControlResponse::PairingRequired {} => admitting.pair().await?,
                other => other,
            }
        }
        ControlResponse::PairingRequired {} => admitting.pair().await?,
        other => other,
    };
    match greeting {
        // A host this device doesn't know gets no session until pairing proved it, even if it says hello.
        ControlResponse::Hello { host } if known || admitting.paired => Ok(Admission {
            host,
            paired_host_key: admitting.paired.then_some(admitting.host_key),
            accepted_password: admitting.accepted,
        }),
        ControlResponse::Hello { .. } => Err(ClientError::PairingUnverified),
        ControlResponse::AuthenticationFailed { reason } => Err(ClientError::AuthenticationFailed { reason }),
        _ => Err(unexpected()),
    }
}

struct Admitting<'a, C> {
    control: &'a C,
    admitter: &'a dyn Admitter,
    client: ClientInfo,
    /// The saved password, which goes before the person is asked.
    password: Option<String>,
    own_key: String,
    host_key: String,
    /// The host let this device in after a code passed in this connection.
    paired: bool,
    /// A password the person typed that the host took.
    accepted: Option<String>,
}

enum Asked {
    Person(PairingAnswer),
    /// The host spoke first, as when its pairing window closed.
    Host(ControlResponse),
}

enum Proof {
    Passed,
    Rejected(CodeRejection),
    /// Anything else the host said instead, as why it ended the pairing.
    Host(ControlResponse),
}

impl<C: Control> Admitting<'_, C> {
    /// Pairs by the code the host shows, then gives the host's answer: `hello` once it let this device in.
    async fn pair(&mut self) -> Result<ControlResponse, ClientError> {
        self.control.send(ControlRequest::RequestCode { client: self.client.clone() });
        match self.control.next_reply().await? {
            ControlResponse::EnterCode {} => {}
            other => return Ok(other),
        }
        let mut issue = None;
        loop {
            let typed = match self.ask(PairingPrompt::EnterCode { issue }).await? {
                Asked::Person(PairingAnswer::Code { code }) => code,
                Asked::Person(PairingAnswer::Password { .. } | PairingAnswer::Cancel) => {
                    return Err(ClientError::PairingDeclined);
                }
                Asked::Host(message) => return Ok(message),
            };
            let code: String = typed.chars().filter(char::is_ascii_digit).collect();
            if passkey_bit(0, code.clone()).is_none() {
                issue = Some(CodeIssue::Wrong);
                continue;
            }
            if TRIED.lock().unwrap_or_else(PoisonError::into_inner).contains(&code) {
                issue = Some(CodeIssue::AlreadyTried);
                continue;
            }
            match self.prove(&code).await? {
                Proof::Passed => {
                    return match self.control.next_reply().await? {
                        ControlResponse::PasswordRequired { user } => self.give_password(user, true).await,
                        other => Ok(other),
                    };
                }
                Proof::Rejected(CodeRejection::Wrong) => issue = Some(CodeIssue::Wrong),
                Proof::Rejected(CodeRejection::TooSoon) => issue = Some(CodeIssue::TooSoon),
                Proof::Host(message) => return Ok(message),
            }
        }
    }

    /// Gives the password of `user`, the saved one first, else one the person types now, and asks again after each one
    /// the host turns down. Notes what the host took once it let this device in: that it `paired` in this connection,
    /// and a password typed now.
    async fn give_password(&mut self, user: MacUser, paired: bool) -> Result<ControlResponse, ClientError> {
        let mut saved = self.password.clone();
        let mut wrong = false;
        loop {
            let given = match saved.take() {
                Some(saved) => saved,
                None => match self.ask(PairingPrompt::Password { user: user.clone(), wrong }).await? {
                    Asked::Person(PairingAnswer::Password { password }) => password,
                    Asked::Person(PairingAnswer::Code { .. } | PairingAnswer::Cancel) => {
                        return Err(ClientError::PairingDeclined);
                    }
                    Asked::Host(message) => return Ok(message),
                },
            };
            self.control.send(ControlRequest::Authenticate { password: given.clone(), client: self.client.clone() });
            match self.control.next_reply().await? {
                ControlResponse::PasswordRejected {} => wrong = true,
                hello @ ControlResponse::Hello { .. } => {
                    self.paired = paired;
                    if self.password.as_ref() != Some(&given) {
                        self.accepted = Some(given);
                    }
                    return Ok(hello);
                }
                other => return Ok(other),
            }
        }
    }

    /// The passkey rounds for `code` (`Host/Protocol/v1.md`). Ends as `PairingUnverified` the moment the host's
    /// commitment doesn't open to this end's bit: the host doesn't know the code, so the password stays here.
    async fn prove(&self, code: &str) -> Result<Proof, ClientError> {
        let random = SystemRandom::new();
        for round in 0..ROUNDS {
            let bit = passkey_bit(round, code.to_owned()).ok_or(ClientError::PairingUnverified)?;
            let nonce = ring::rand::generate::<[u8; NONCE_LEN]>(&random)
                .map_err(|_| ClientError::Other { detail: "No random bytes".into() })?
                .expose()
                .to_vec();
            let commitment =
                passkey_commitment(PasskeyRole::Phone, self.own_key.clone(), self.host_key.clone(), round, nonce.clone(), bit);
            self.control.send(ControlRequest::PasskeyCommit { round: Integer(round.into()), commitment });
            let host_commitment = match self.control.next_reply().await? {
                ControlResponse::PasskeyCommit { round: echoed, commitment } if echoed == Integer(round.into()) => commitment,
                ControlResponse::CodeRejected { reason } => return Ok(Proof::Rejected(reason)),
                other => return Ok(Proof::Host(other)),
            };
            // From the first reveal on, the code must never be tried again, or a device in between could learn it a few
            // bits at a time: the host uses it up whatever happens, so trying it again could only help such a device.
            TRIED.lock().unwrap_or_else(PoisonError::into_inner).insert(code.to_owned());
            self.control.send(ControlRequest::PasskeyReveal { round: Integer(round.into()), nonce });
            let host_nonce = match self.control.next_reply().await? {
                ControlResponse::PasskeyReveal { round: echoed, nonce } if echoed == Integer(round.into()) => nonce,
                ControlResponse::CodeRejected { reason } => return Ok(Proof::Rejected(reason)),
                other => return Ok(Proof::Host(other)),
            };
            let opens = passkey_opens(
                host_commitment,
                PasskeyRole::Host,
                self.own_key.clone(),
                self.host_key.clone(),
                round,
                host_nonce,
                bit,
            );
            if !opens {
                return Err(ClientError::PairingUnverified);
            }
        }
        Ok(Proof::Passed)
    }

    /// Asks the person `prompt` while the host may still speak; whichever comes first decides, and the question is
    /// dropped if the host does.
    async fn ask(&self, prompt: PairingPrompt) -> Result<Asked, ClientError> {
        tokio::select! {
            biased;
            answer = self.admitter.ask(prompt) => Ok(Asked::Person(answer)),
            reply = self.control.next_reply() => reply.map(Asked::Host),
        }
    }
}

fn unexpected() -> ClientError {
    ClientError::ProtocolViolation { detail: "Unexpected reply".into() }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::codec::{AuthenticationFailure, DeviceKind, HostPlatform};

    const HOST_KEY: &str = "host-key";
    const PHONE_KEY: &str = "phone-key";
    const PASSWORD: &str = "hunter2";

    /// A host that answers as the protocol says, with the code it shows and its user's password.
    struct Host {
        code: &'static str,
        /// Whether its commitments are to the code's bits; false plays a device in between, which doesn't know the code.
        honest: bool,
        /// Said right after `enterCode`, as a pairing window that closes while the person types.
        after_code: Vec<ControlResponse>,
        state: Mutex<HostState>,
    }

    #[derive(Default)]
    struct HostState {
        replies: VecDeque<ControlResponse>,
        sent: Vec<ControlRequest>,
        phone_commitment: Vec<u8>,
        nonce: Vec<u8>,
    }

    impl Host {
        fn new(code: &'static str, greeting: ControlResponse) -> Self {
            let state = HostState { replies: VecDeque::from([greeting]), ..HostState::default() };
            Host { code, honest: true, after_code: Vec::new(), state: Mutex::new(state) }
        }

        fn sent(&self) -> Vec<ControlRequest> {
            self.state.lock().unwrap().sent.clone()
        }

        fn answer(&self, state: &mut HostState, request: &ControlRequest) -> Vec<ControlResponse> {
            match request {
                ControlRequest::RequestPairing {} => vec![ControlResponse::PairingRequired {}],
                ControlRequest::RequestCode { .. } => {
                    [vec![ControlResponse::EnterCode {}], self.after_code.clone()].concat()
                }
                ControlRequest::PasskeyCommit { round, commitment } => {
                    state.phone_commitment = commitment.clone();
                    state.nonce = vec![round.0 as u8; NONCE_LEN];
                    let bit = passkey_bit(round.0 as u8, self.code.into()).unwrap() ^ u8::from(!self.honest);
                    let own = passkey_commitment(
                        PasskeyRole::Host,
                        HOST_KEY.into(),
                        PHONE_KEY.into(),
                        round.0 as u8,
                        state.nonce.clone(),
                        bit,
                    );
                    vec![ControlResponse::PasskeyCommit { round: *round, commitment: own }]
                }
                ControlRequest::PasskeyReveal { round, nonce } => {
                    let bit = passkey_bit(round.0 as u8, self.code.into()).unwrap();
                    let opens = passkey_opens(
                        state.phone_commitment.clone(),
                        PasskeyRole::Phone,
                        HOST_KEY.into(),
                        PHONE_KEY.into(),
                        round.0 as u8,
                        nonce.clone(),
                        bit,
                    );
                    if self.honest && !opens {
                        return vec![ControlResponse::CodeRejected { reason: CodeRejection::Wrong }];
                    }
                    let reveal = ControlResponse::PasskeyReveal { round: *round, nonce: state.nonce.clone() };
                    if round.0 as u8 == ROUNDS - 1 {
                        return vec![reveal, ControlResponse::PasswordRequired { user: user() }];
                    }
                    vec![reveal]
                }
                ControlRequest::Authenticate { password, .. } if password == PASSWORD => vec![hello()],
                ControlRequest::Authenticate { .. } => vec![ControlResponse::PasswordRejected {}],
                _ => Vec::new(),
            }
        }
    }

    impl Control for Host {
        fn send(&self, request: ControlRequest) {
            let mut state = self.state.lock().unwrap();
            let replies = self.answer(&mut state, &request);
            state.sent.push(request);
            state.replies.extend(replies);
        }

        async fn next_reply(&self) -> Result<ControlResponse, ClientError> {
            let reply = self.state.lock().unwrap().replies.pop_front();
            reply.ok_or(ClientError::ConnectionClosed)
        }

        fn peer_key(&self) -> Option<String> {
            Some(HOST_KEY.into())
        }
    }

    /// The person: knows the hosts in `known` and gives `answers` in order, then never answers.
    struct Person {
        known: bool,
        answers: Mutex<VecDeque<PairingAnswer>>,
        asked: Mutex<Vec<PairingPrompt>>,
        /// Set when a question left unanswered was dropped.
        dropped: Arc<AtomicBool>,
    }

    impl Person {
        fn new(known: bool, answers: Vec<PairingAnswer>) -> Self {
            Person {
                known,
                answers: Mutex::new(answers.into()),
                asked: Mutex::new(Vec::new()),
                dropped: Arc::new(AtomicBool::new(false)),
            }
        }

        fn asked(&self) -> Vec<PairingPrompt> {
            self.asked.lock().unwrap().clone()
        }
    }

    struct SetOnDrop(Arc<AtomicBool>);

    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl Admitter for Person {
        fn knows_host(&self, key: String) -> bool {
            self.known && key == HOST_KEY
        }

        async fn ask(&self, prompt: PairingPrompt) -> PairingAnswer {
            self.asked.lock().unwrap().push(prompt);
            let answer = self.answers.lock().unwrap().pop_front();
            if let Some(answer) = answer {
                return answer;
            }
            let _dropped = SetOnDrop(self.dropped.clone());
            std::future::pending().await
        }
    }

    fn user() -> MacUser {
        MacUser { name: "Ann".into(), picture: None, computer_name: "Studio".into() }
    }

    fn hello() -> ControlResponse {
        ControlResponse::Hello {
            host: HostInfo {
                computer_name: "Studio".into(),
                platform: HostPlatform::Macos,
                version: "0.1.7".into(),
                features: vec![HostFeature::MenuBar],
                agent_providers: Vec::new(),
                controller: None,
                locked: None,
                update: None,
            },
        }
    }

    fn client() -> ClientInfo {
        ClientInfo { name: "Phone".into(), kind: DeviceKind::Iphone }
    }

    fn code(code: &str) -> PairingAnswer {
        PairingAnswer::Code { code: code.into() }
    }

    fn password(password: &str) -> PairingAnswer {
        PairingAnswer::Password { password: password.into() }
    }

    async fn run(host: &Host, person: &Person, saved: Option<&str>, may_pair: bool) -> Result<Admission, ClientError> {
        admit(host, person, client(), saved.map(String::from), may_pair, PHONE_KEY.into()).await
    }

    fn authenticated(host: &Host) -> usize {
        host.sent().iter().filter(|request| matches!(request, ControlRequest::Authenticate { .. })).count()
    }

    #[tokio::test]
    async fn a_known_host_saying_hello_lets_in_at_once() {
        let host = Host::new("100000", hello());
        let person = Person::new(true, Vec::new());
        let admission = run(&host, &person, None, true).await.unwrap();
        assert_eq!(admission.host.computer_name, "Studio");
        assert_eq!((admission.paired_host_key, admission.accepted_password), (None, None));
        assert!(host.sent().is_empty() && person.asked().is_empty());
    }

    #[tokio::test]
    async fn the_saved_password_goes_first_and_is_not_noted_again() {
        let host = Host::new("100001", ControlResponse::PasswordRequired { user: user() });
        let person = Person::new(true, Vec::new());
        let admission = run(&host, &person, Some(PASSWORD), true).await.unwrap();
        assert_eq!(admission.accepted_password, None);
        assert!(person.asked().is_empty());
        assert_eq!(authenticated(&host), 1);
    }

    #[tokio::test]
    async fn a_wrong_saved_password_asks_the_person_and_notes_what_they_typed() {
        let host = Host::new("100002", ControlResponse::PasswordRequired { user: user() });
        let person = Person::new(true, vec![password(PASSWORD)]);
        let admission = run(&host, &person, Some("stale"), true).await.unwrap();
        assert_eq!(admission.accepted_password.as_deref(), Some(PASSWORD));
        assert_eq!(person.asked(), vec![PairingPrompt::Password { user: user(), wrong: true }]);
    }

    #[tokio::test]
    async fn an_unknown_host_pairs_by_its_code_then_takes_the_password() {
        let host = Host::new("123456", ControlResponse::PairingRequired {});
        let person = Person::new(false, vec![code("123 456"), password(PASSWORD)]);
        let admission = run(&host, &person, None, true).await.unwrap();
        assert_eq!(admission.paired_host_key.as_deref(), Some(HOST_KEY));
        assert_eq!(admission.accepted_password.as_deref(), Some(PASSWORD));
        assert_eq!(
            person.asked(),
            vec![PairingPrompt::EnterCode { issue: None }, PairingPrompt::Password { user: user(), wrong: false }]
        );
    }

    #[tokio::test]
    async fn a_host_saying_hello_by_an_unknown_key_is_asked_to_pair() {
        let host = Host::new("234567", hello());
        let person = Person::new(false, vec![code("234567"), password(PASSWORD)]);
        let admission = run(&host, &person, Some(PASSWORD), true).await.unwrap();
        assert!(matches!(host.sent()[0], ControlRequest::RequestPairing {}));
        assert_eq!(admission.paired_host_key.as_deref(), Some(HOST_KEY));
        // The saved password went after the code passed, so nothing typed is noted.
        assert_eq!(admission.accepted_password, None);
    }

    #[tokio::test]
    async fn a_host_that_doesnt_know_the_code_never_gets_the_password() {
        let mut host = Host::new("345678", ControlResponse::PairingRequired {});
        host.honest = false;
        let person = Person::new(false, vec![code("345678")]);
        let error = run(&host, &person, Some(PASSWORD), true).await.unwrap_err();
        assert!(matches!(error, ClientError::PairingUnverified));
        assert_eq!(authenticated(&host), 0);
    }

    #[tokio::test]
    async fn the_host_ending_pairing_drops_the_question() {
        let mut host = Host::new("456789", ControlResponse::PairingRequired {});
        host.after_code = vec![ControlResponse::AuthenticationFailed { reason: AuthenticationFailure::PairingClosed }];
        let person = Person::new(false, Vec::new());
        let error = run(&host, &person, None, true).await.unwrap_err();
        assert!(matches!(error, ClientError::AuthenticationFailed { reason: AuthenticationFailure::PairingClosed }));
        assert!(person.dropped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn malformed_wrong_and_tried_codes_are_asked_again() {
        let host = Host::new("222222", ControlResponse::PairingRequired {});
        let person = Person::new(false, vec![code("12a"), code("111111"), code("111111"), code("222222"), password(PASSWORD)]);
        run(&host, &person, None, true).await.unwrap();
        let issues: Vec<_> = person
            .asked()
            .into_iter()
            .filter_map(|prompt| match prompt {
                PairingPrompt::EnterCode { issue } => Some(issue),
                PairingPrompt::Password { .. } => None,
            })
            .collect();
        assert_eq!(issues, vec![None, Some(CodeIssue::Wrong), Some(CodeIssue::Wrong), Some(CodeIssue::AlreadyTried)]);
    }

    #[tokio::test]
    async fn cancelling_declines_pairing() {
        let host = Host::new("567890", ControlResponse::PairingRequired {});
        let person = Person::new(false, vec![PairingAnswer::Cancel]);
        let error = run(&host, &person, None, true).await.unwrap_err();
        assert!(matches!(error, ClientError::PairingDeclined));
    }

    #[tokio::test]
    async fn without_pairing_an_unknown_host_is_refused_before_asking() {
        let host = Host::new("678901", ControlResponse::PasswordRequired { user: user() });
        let person = Person::new(false, Vec::new());
        let error = run(&host, &person, Some(PASSWORD), false).await.unwrap_err();
        assert!(matches!(error, ClientError::PairingUnverified));
        assert!(host.sent().is_empty() && person.asked().is_empty());
    }
}

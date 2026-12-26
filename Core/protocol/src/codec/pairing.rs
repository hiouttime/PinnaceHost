//! Section 6: the pairing code a host shows, and the exchange that checks it: SPAKE2 with the code as its password and
//! both TLS keys as its identities, then a confirmation from each end. Whoever is at the other end, a device in between
//! included, gets one guess at the code per exchange, and nothing to try codes against afterwards.

use std::sync::Arc;

use rand_core::{CryptoRng, OsRng, RngCore};
use ring::hmac;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use unicode_segmentation::UnicodeSegmentation;

/// The most bytes of UTF-8 a device's name takes in a message.
pub const MAX_DEVICE_NAME: usize = 48;

/// `tag`, then each part after its u32 big-endian length.
pub fn framed(tag: &str, parts: &[&[u8]]) -> Vec<u8> {
    let mut input = tag.as_bytes().to_vec();
    for part in parts {
        input.extend_from_slice(&(part.len() as u32).to_be_bytes());
        input.extend_from_slice(part);
    }
    input
}

/// The six digits a host shows for the `index`th code from `secret`: the first 8 bytes of HMAC-SHA256 over the framed
/// index, as a big-endian number, mod 1,000,000.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn pairing_code(secret: Vec<u8>, index: u64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);
    let tag = hmac::sign(&key, &framed("pinnace-code-v1", &[&index.to_be_bytes()]));
    let value = u64::from_be_bytes(tag.as_ref()[..8].try_into().unwrap()) % 1_000_000;
    format!("{value:06}")
}

/// The client's end of a check of the code its person typed.
pub struct ClientCodeExchange(Spake2<Ed25519Group>);

impl ClientCodeExchange {
    /// Starts it, with the client's message.
    pub fn start(code: &str, client_key: &str, host_key: &str) -> (Self, Vec<u8>) {
        Self::start_with_rng(code, client_key, host_key, OsRng)
    }

    /// `start` with the random numbers of `rng`, for the test vectors.
    pub fn start_with_rng(
        code: &str,
        client_key: &str,
        host_key: &str,
        rng: impl CryptoRng + RngCore,
    ) -> (Self, Vec<u8>) {
        let (client, host) = (Identity::new(client_key.as_bytes()), Identity::new(host_key.as_bytes()));
        let (exchange, message) = Spake2::start_a_with_rng(&Password::new(code), &client, &host, rng);
        (ClientCodeExchange(exchange), message)
    }

    /// The key that came of it, which is the host's too only if both ends used the same code and see the same TLS keys.
    /// None if `host_message` isn't a host's message.
    pub fn finish(self, host_message: &[u8]) -> Option<CodeKey> {
        self.0.finish(host_message).ok().map(CodeKey::new)
    }
}

/// Which end confirms that it has the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeEnd {
    Client,
    Host,
}

/// The key an exchange came to at one end.
pub struct CodeKey(hmac::Key);

impl CodeKey {
    fn new(key: Vec<u8>) -> Self {
        CodeKey(hmac::Key::new(hmac::HMAC_SHA256, &key))
    }

    /// What end `by` sends to show it has the key.
    pub fn confirmation(&self, by: CodeEnd) -> Vec<u8> {
        hmac::sign(&self.0, Self::label(by)).as_ref().to_vec()
    }

    pub fn confirms(&self, by: CodeEnd, confirmation: &[u8]) -> bool {
        hmac::verify(&self.0, Self::label(by), confirmation).is_ok()
    }

    fn label(by: CodeEnd) -> &'static [u8] {
        match by {
            CodeEnd::Client => b"pinnace-code-client-v1",
            CodeEnd::Host => b"pinnace-code-host-v1",
        }
    }
}

/// The host's end of a check of the code it shows. It gives the host's confirmation only for the client's, so a device
/// that doesn't know the code gets nothing to try codes against.
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct HostCodeExchange {
    message: Vec<u8>,
    key: CodeKey,
}

/// Answers `client_message`, which starts a client's exchange, for the code the host shows. None if it isn't a client's
/// message.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn answer_code_exchange(
    code: String,
    client_key: String,
    host_key: String,
    client_message: Vec<u8>,
) -> Option<Arc<HostCodeExchange>> {
    answer_code_exchange_with_rng(&code, &client_key, &host_key, &client_message, OsRng)
}

/// `answer_code_exchange` with the random numbers of `rng`, for the test vectors.
pub fn answer_code_exchange_with_rng(
    code: &str,
    client_key: &str,
    host_key: &str,
    client_message: &[u8],
    rng: impl CryptoRng + RngCore,
) -> Option<Arc<HostCodeExchange>> {
    let (client, host) = (Identity::new(client_key.as_bytes()), Identity::new(host_key.as_bytes()));
    let (exchange, message) = Spake2::<Ed25519Group>::start_b_with_rng(&Password::new(code), &client, &host, rng);
    let key = CodeKey::new(exchange.finish(client_message).ok()?);
    Some(Arc::new(HostCodeExchange { message, key }))
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl HostCodeExchange {
    /// The host's message.
    pub fn message(&self) -> Vec<u8> {
        self.message.clone()
    }

    /// The host's confirmation, once `client_confirmation` shows that the client's person typed the code. None if it
    /// doesn't.
    pub fn confirm(&self, client_confirmation: Vec<u8>) -> Option<Vec<u8>> {
        self.key.confirms(CodeEnd::Client, &client_confirmation).then(|| self.key.confirmation(CodeEnd::Host))
    }
}

/// A device's name as it goes in a message: without control characters, and cut to 48 bytes of UTF-8 between
/// characters as a person sees them.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn device_name(name: String) -> String {
    let plain: String = name.chars().filter(|character| !character.is_control()).collect();
    let mut shortened = String::new();
    // By whole characters as a person sees them, so a family emoji isn't left half a family.
    for character in plain.graphemes(true) {
        if shortened.len() + character.len() > MAX_DEVICE_NAME {
            break;
        }
        shortened.push_str(character);
    }
    shortened
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing() {
        assert_eq!(framed("t", &[b"ab", b""]), vec![b't', 0, 0, 0, 2, b'a', b'b', 0, 0, 0, 0]);
    }

    #[test]
    fn code_matches_hmac_definition() {
        let secret = [7u8; 32];
        let input = [&b"pinnace-code-v1"[..], &[0, 0, 0, 8], &3u64.to_be_bytes()].concat();
        let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &secret), &input);
        let value = tag.as_ref()[..8].iter().fold(0u64, |value, byte| value << 8 | u64::from(*byte)) % 1_000_000;
        assert_eq!(pairing_code(secret.to_vec(), 3), format!("{value:06}"));
        assert_ne!(pairing_code(secret.to_vec(), 0), pairing_code(secret.to_vec(), 1));
    }

    /// One exchange: the client's key, and the host's end.
    fn exchange(typed: &str, shown: &str, client_sees: [&str; 2], host_sees: [&str; 2]) -> (CodeKey, Arc<HostCodeExchange>) {
        let (client, message) = ClientCodeExchange::start(typed, client_sees[0], client_sees[1]);
        let host = answer_code_exchange(shown.into(), host_sees[0].into(), host_sees[1].into(), message).unwrap();
        (client.finish(&host.message()).unwrap(), host)
    }

    #[test]
    fn both_ends_confirm_the_same_code() {
        let keys = ["client", "host"];
        let (client, host) = exchange("042917", "042917", keys, keys);
        let confirmation = host.confirm(client.confirmation(CodeEnd::Client)).unwrap();
        assert!(client.confirms(CodeEnd::Host, &confirmation));
        // One end's confirmation doesn't stand for the other's.
        assert!(!client.confirms(CodeEnd::Host, &client.confirmation(CodeEnd::Client)));
        assert!(!client.confirms(CodeEnd::Host, &confirmation[..31]));
    }

    #[test]
    fn another_code_or_another_key_confirms_nothing() {
        let keys = ["client", "host"];
        // A device in between shows each end its own key in place of the other's.
        for (typed, client_sees, host_sees) in [
            ("042918", keys, keys),
            ("042917", ["client", "between"], keys),
            ("042917", keys, ["between", "host"]),
        ] {
            let (client, host) = exchange(typed, "042917", client_sees, host_sees);
            assert_eq!(host.confirm(client.confirmation(CodeEnd::Client)), None);
            assert!(!client.confirms(CodeEnd::Host, &host.key.confirmation(CodeEnd::Host)));
        }
    }

    #[test]
    fn a_message_that_isnt_the_other_ends_is_refused() {
        let answer = |message: Vec<u8>| answer_code_exchange("042917".into(), "client".into(), "host".into(), message);
        let start = || ClientCodeExchange::start("042917", "client", "host");
        let host = answer(start().1).unwrap();
        assert!(answer(Vec::new()).is_none());
        assert!(answer(start().1[..32].to_vec()).is_none());
        assert!(answer(host.message()).is_none(), "a host's own kind of message");
        let (client, message) = start();
        assert!(client.finish(&message).is_none(), "the client's own message sent back");
        // A side byte and 32 bytes that are no point of the curve.
        assert!(answer([vec![0x41], vec![0x02], vec![0; 31]].concat()).is_none());
    }

    #[test]
    fn device_names_fit_48_bytes_without_control_characters() {
        assert_eq!(device_name("iPhone".into()), "iPhone");
        assert_eq!(device_name("a\u{0}b\nc\u{7f}\u{85}d".into()), "abcd");
        // Sixteen three-byte characters fit; the seventeenth doesn't, and isn't cut in half.
        assert_eq!(device_name("时".repeat(20)), "时".repeat(16));
        assert_eq!(device_name(format!("ab{}", "时".repeat(20))), format!("ab{}", "时".repeat(15)));
        assert_eq!(device_name("a".repeat(60)).len(), MAX_DEVICE_NAME);
        // A character of several scalars goes whole or not at all.
        assert_eq!(device_name(format!("{}👨‍👩‍👧", "a".repeat(40))), "a".repeat(40));
        assert_eq!(device_name(format!("{}e\u{301}", "a".repeat(47))), "a".repeat(47));
    }
}

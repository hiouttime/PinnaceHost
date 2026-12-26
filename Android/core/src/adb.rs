//! Wireless debugging from the device itself, as `adb pair` and `adb shell` do it from a computer. The app runs these
//! as its own user, so it can start the host as the shell user with no computer and no root. Both take the app's RSA
//! key, a PKCS#8 file: pairing hands adbd its public half, and adbd wants the same key's certificate at each connection.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::sync::Arc;

use anyhow::Context;
use base64::Engine;
use curve25519_dalek::constants::ED25519_BASEPOINT_POINT;
use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::Identity;
use num_bigint::BigUint;
use ring::{aead, digest, hkdf};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};

/// The exit status when adbd turned the code down, which the app tells apart from other failures.
const WRONG_CODE: i32 = 2;

// Pairing packets (adb's `pairing_connection.cpp`): `[u8 version][u8 type][u32 BE size]`, then the payload.
const PAIRING_VERSION: u8 = 1;
const SPAKE2_MSG: u8 = 0;
const PEER_INFO: u8 = 1;
/// A peer info is `[u8 type][data]`, zero-padded; type 0 is an RSA public key in adb's format.
const PEER_INFO_SIZE: usize = 8192;

const CLIENT_NAME: &[u8] = b"adb pair client\0";
const SERVER_NAME: &[u8] = b"adb pair server\0";
/// BoringSSL's SPAKE2 points (`crypto/curve25519/spake25519.cc`), encoded.
const M: [u8; 32] = hex32("5ada7e4bf6ddd9adb6626d32131c6b5c51a1e347a3478f53cfcf441b88eed12e");
const N: [u8; 32] = hex32("10e3df0ae37d8e7a99b5fe74b44672103dbddcbd06af680d71329a11693bc778");
/// The order of edwards25519's prime-order subgroup, little-endian.
const ORDER: [u8; 32] = hex32("edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010");

// adb messages: six little-endian words, `command arg0 arg1 length checksum magic`, then the data.
const CNXN: u32 = 0x4e58_4e43;
const OPEN: u32 = 0x4e45_504f;
const OKAY: u32 = 0x5941_4b4f;
const CLSE: u32 = 0x4553_4c43;
const WRTE: u32 = 0x4554_5257;
const STLS: u32 = 0x534c_5453;
const VERSION: u32 = 0x0100_0001;
const STLS_VERSION: u32 = 0x0100_0000;
const MAX_DATA: u32 = 256 * 1024;

/// `adb pair 127.0.0.1:<port> <code>`: proves the code Settings shows and hands adbd the key, which may connect from
/// then on.
pub fn pair(args: &[String]) -> anyhow::Result<()> {
    let [port, key, code] = args else { anyhow::bail!("usage: adb-pair <port> <key file> <code>") };
    let key = Key::load(key)?;
    let mut tls = tls(TcpStream::connect((Ipv4Addr::LOCALHOST, port.parse::<u16>()?))?, &key)?;
    // The code is bound to this TLS connection, so no one between can relay the exchange.
    let mut password = code.as_bytes().to_vec();
    password.extend_from_slice(&tls.conn.export_keying_material([0; 64], b"adb-label\0", None)?);
    let spake = Spake2::start(&password);
    write_packet(&mut tls, SPAKE2_MSG, &spake.message)?;
    let cipher = spake.finish(&read_packet(&mut tls, SPAKE2_MSG)?)?;
    let mut info = vec![0; PEER_INFO_SIZE];
    info[1..][..key.public.len()].copy_from_slice(key.public.as_bytes());
    // Each side seals one message, so both nonces are the first of their sequence.
    cipher
        .seal_in_place_append_tag(aead::Nonce::assume_unique_for_key([0; 12]), aead::Aad::empty(), &mut info)
        .map_err(|_| anyhow::anyhow!("could not seal the peer info"))?;
    write_packet(&mut tls, PEER_INFO, &info)?;
    let mut theirs = read_packet(&mut tls, PEER_INFO)?;
    // Another code gives another key, so adbd's peer info does not open.
    if cipher.open_in_place(aead::Nonce::assume_unique_for_key([0; 12]), aead::Aad::empty(), &mut theirs).is_err() {
        eprintln!("Wrong pairing code");
        std::process::exit(WRONG_CODE);
    }
    Ok(())
}

/// `adb -s 127.0.0.1:<port> shell <command>`: runs `command` as the shell user and prints what it writes.
pub fn shell(args: &[String]) -> anyhow::Result<()> {
    let [port, key, command] = args else { anyhow::bail!("usage: adb-shell <port> <key file> <command>") };
    let key = Key::load(key)?;
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port.parse::<u16>()?))?;
    write_message(&mut socket, CNXN, VERSION, MAX_DATA, b"host::\0")?;
    anyhow::ensure!(read_message(&mut socket)?.command == STLS, "adbd did not ask for TLS");
    write_message(&mut socket, STLS, STLS_VERSION, 0, &[])?;
    let mut tls = tls(socket, &key)?;
    // adbd checks the certificate against the keys it paired with after the handshake, and hangs up on others.
    let connected = read_message(&mut tls).context("adbd refused the key: pair again")?;
    anyhow::ensure!(connected.command == CNXN, "adbd did not connect");
    write_message(&mut tls, OPEN, 1, 0, format!("shell:{command}\0").as_bytes())?;
    loop {
        let message = read_message(&mut tls)?;
        match message.command {
            OKAY => {}
            WRTE => {
                std::io::stdout().write_all(&message.data)?;
                write_message(&mut tls, OKAY, 1, message.arg0, &[])?;
            }
            CLSE => return Ok(()),
            other => anyhow::bail!("unexpected adb message {other:#x}"),
        }
    }
}

/// The app's adb key: its public half in adb's format, which pairing hands adbd, and a certificate for TLS.
struct Key {
    pkcs8: Vec<u8>,
    public: String,
    certificate: CertificateDer<'static>,
}

impl Key {
    fn load(path: &str) -> anyhow::Result<Self> {
        let pkcs8 = std::fs::read(path).with_context(|| format!("reading {path}"))?;
        let rsa = ring::rsa::KeyPair::from_pkcs8(&pkcs8).map_err(|error| anyhow::anyhow!("adb key: {error}"))?;
        let components = ring::rsa::PublicKeyComponents::<Vec<u8>>::from(rsa.public());
        anyhow::ensure!(components.n.len() == 256, "adb takes 2048-bit RSA keys");
        // adb's RSAPublicKey (libcrypto_utils/android_pubkey.cpp): the modulus as little-endian words, with the
        // Montgomery constants adbd's verifier works with.
        let modulus = BigUint::from_bytes_be(&components.n);
        let r32 = BigUint::from(1u64 << 32);
        let n0inv = &r32 - (&modulus % &r32).modinv(&r32).context("RSA modulus is even")?;
        let rr = (BigUint::from(1u8) << 4096u32) % &modulus;
        let words = |value: &BigUint| {
            let mut bytes = value.to_bytes_le();
            bytes.resize(256, 0);
            bytes
        };
        let mut encoded = 64u32.to_le_bytes().to_vec();
        encoded.extend(u32::try_from(&n0inv)?.to_le_bytes());
        encoded.extend(words(&modulus));
        encoded.extend(words(&rr));
        encoded.extend(u32::try_from(&BigUint::from_bytes_be(&components.e))?.to_le_bytes());
        // What follows the key is the name Settings lists the pairing under. One word: it drops a name with a space.
        let public = format!("{} PinnaceHost", base64::engine::general_purpose::STANDARD.encode(encoded));
        let signing = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(
            &PrivatePkcs8KeyDer::from(pkcs8.as_slice()),
            &rcgen::PKCS_RSA_SHA256,
        )?;
        let certificate = rcgen::CertificateParams::default().self_signed(&signing)?.der().clone();
        Ok(Key { pkcs8, public, certificate })
    }
}

/// BoringSSL's SPAKE2 over edwards25519, as the client (`alice`), which adbd runs as the server. Scalars are 256-bit
/// integers, not reduced, since BoringSSL multiplies by them as they are.
struct Spake2 {
    private: [u8; 32],
    password: [u8; 32],
    hash: [u8; 64],
    message: [u8; 32],
}

impl Spake2 {
    fn start(password: &[u8]) -> Self {
        // A multiple of the cofactor, which clears the small-order part of the peer's point.
        let mut private = Scalar::from_bytes_mod_order_wide(&rand::random()).to_bytes();
        (0..3).for_each(|_| double(&mut private));
        let hash: [u8; 64] = digest::digest(&digest::SHA512, password).as_ref().try_into().expect("SHA-512 is 64 bytes");
        // BoringSSL adds multiples of the order to the password's scalar until it is a multiple of eight, to make up
        // for a lost cofactor multiplication; the masks have to match it bit for bit.
        let mut scalar = Scalar::from_bytes_mod_order_wide(&hash).to_bytes();
        let mut order = ORDER;
        for bit in 0..3 {
            if scalar[0] >> bit & 1 == 1 {
                add(&mut scalar, &order);
            }
            double(&mut order);
        }
        let mask = times(&CompressedEdwardsY(M).decompress().expect("M is a point"), &scalar);
        let message = (times(&ED25519_BASEPOINT_POINT, &private) + mask).compress().to_bytes();
        Spake2 { private, password: scalar, hash, message }
    }

    /// The pairing cipher, from the server's message.
    fn finish(&self, theirs: &[u8]) -> anyhow::Result<aead::LessSafeKey> {
        let theirs: [u8; 32] = theirs.try_into().context("SPAKE2 message is not 32 bytes")?;
        let masked = CompressedEdwardsY(theirs).decompress().context("SPAKE2 message is not a point")?;
        let mask = times(&CompressedEdwardsY(N).decompress().expect("N is a point"), &self.password);
        let shared = times(&(masked - mask), &self.private).compress();
        let mut hash = digest::Context::new(&digest::SHA512);
        let fields: [&[u8]; 6] = [CLIENT_NAME, SERVER_NAME, &self.message, &theirs, shared.as_bytes(), &self.hash];
        for field in fields {
            hash.update(&(field.len() as u64).to_le_bytes());
            hash.update(field);
        }
        let secret = hkdf::Salt::new(hkdf::HKDF_SHA256, &[]).extract(hash.finish().as_ref());
        let key = secret
            .expand(&[b"adb pairing_auth aes-128-gcm key"], &aead::AES_128_GCM)
            .map_err(|_| anyhow::anyhow!("could not derive the pairing key"))?;
        Ok(aead::LessSafeKey::new(aead::UnboundKey::from(key)))
    }
}

/// `scalar`·`point` by double-and-add over all 256 bits. Not constant-time: it runs once per pairing, over loopback.
fn times(point: &EdwardsPoint, scalar: &[u8; 32]) -> EdwardsPoint {
    (0..256).rev().fold(EdwardsPoint::identity(), |sum, bit| {
        let doubled = sum + sum;
        if scalar[bit / 8] >> (bit % 8) & 1 == 1 { doubled + point } else { doubled }
    })
}

/// `a += b` on little-endian 256-bit integers; the values here stay under 2²⁵⁶.
fn add(a: &mut [u8; 32], b: &[u8; 32]) {
    a.iter_mut().zip(b).fold(0u16, |carry, (x, y)| {
        let sum = u16::from(*x) + u16::from(*y) + carry;
        *x = sum as u8;
        sum >> 8
    });
}

fn double(n: &mut [u8; 32]) {
    let copy = *n;
    add(n, &copy);
}

const fn hex32(text: &str) -> [u8; 32] {
    let text = text.as_bytes();
    let mut bytes = [0; 32];
    let mut index = 0;
    while index < 32 {
        bytes[index] = nibble(text[2 * index]) << 4 | nibble(text[2 * index + 1]);
        index += 1;
    }
    bytes
}

const fn nibble(digit: u8) -> u8 {
    match digit {
        b'0'..=b'9' => digit - b'0',
        _ => digit - b'a' + 10,
    }
}

/// A TLS 1.3 client on `socket`, presenting the key's certificate, past the handshake.
fn tls(mut socket: TcpStream, key: &Key) -> anyhow::Result<StreamOwned<ClientConnection, TcpStream>> {
    let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyServer))
        .with_client_auth_cert(vec![key.certificate.clone()], PrivateKeyDer::Pkcs8(key.pkcs8.clone().into()))?;
    let mut connection = ClientConnection::new(Arc::new(config), ServerName::from(IpAddr::from(Ipv4Addr::LOCALHOST)))?;
    while connection.is_handshaking() {
        connection.complete_io(&mut socket)?;
    }
    Ok(StreamOwned::new(connection, socket))
}

/// adbd's certificate is its own and unknown here: what the connection rests on is the pairing code, and later
/// adbd's knowing our key.
#[derive(Debug)]
struct AnyServer;

impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

fn write_packet(stream: &mut impl Write, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut packet = vec![PAIRING_VERSION, kind];
    packet.extend((payload.len() as u32).to_be_bytes());
    packet.extend(payload);
    stream.write_all(&packet)?;
    stream.flush()
}

fn read_packet(stream: &mut impl Read, kind: u8) -> anyhow::Result<Vec<u8>> {
    let mut header = [0; 6];
    stream.read_exact(&mut header)?;
    anyhow::ensure!(header[0] == PAIRING_VERSION && header[1] == kind, "unexpected pairing packet {header:?}");
    let size = u32::from_be_bytes([header[2], header[3], header[4], header[5]]) as usize;
    anyhow::ensure!(size <= 2 * PEER_INFO_SIZE, "pairing packet of {size} bytes");
    let mut payload = vec![0; size];
    stream.read_exact(&mut payload)?;
    Ok(payload)
}

struct Message {
    command: u32,
    arg0: u32,
    data: Vec<u8>,
}

fn write_message(stream: &mut impl Write, command: u32, arg0: u32, arg1: u32, data: &[u8]) -> std::io::Result<()> {
    let checksum: u32 = data.iter().map(|&byte| u32::from(byte)).sum();
    let mut message = Vec::with_capacity(24 + data.len());
    for word in [command, arg0, arg1, data.len() as u32, checksum, !command] {
        message.extend(word.to_le_bytes());
    }
    message.extend(data);
    stream.write_all(&message)?;
    stream.flush()
}

fn read_message(stream: &mut impl Read) -> anyhow::Result<Message> {
    let mut header = [0; 24];
    stream.read_exact(&mut header)?;
    let word = |index: usize| u32::from_le_bytes(header[index * 4..][..4].try_into().expect("four bytes"));
    anyhow::ensure!(word(3) <= MAX_DATA, "adb message of {} bytes", word(3));
    let mut data = vec![0; word(3) as usize];
    stream.read_exact(&mut data)?;
    Ok(Message { command: word(0), arg0: word(1), data })
}

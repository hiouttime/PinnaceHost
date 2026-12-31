//! The microphone as USB sees it: a USB Audio Class 1 microphone, 48 kHz mono, that exists only as the answers of a
//! USB/IP server on the loopback. Windows drives it with its own USB audio driver.
//!
//! USB/IP (https://docs.kernel.org/usb/usbip_protocol.html, big-endian): the virtual controller asks for the device by
//! its bus ID, then sends each USB transfer as a request with a sequence number. Sound transfers ask for some
//! milliseconds of sound each and are answered at the pace a real microphone would fill them, which is the clock the
//! recording app runs on.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows::Win32::System::WindowsProgramming::QueryInterruptTime;

use super::Sound;
use crate::source::Source;

/// The device's name on the bus, any text the controller and the server agree on.
pub const BUS_ID: &str = "1-1";

/// pid.codes', which gives open source projects a product ID each, and the one asked of it for this microphone.
const VENDOR: u16 = 0x1209;
const PRODUCT: u16 = 0x504E;
/// The manufacturer, the product, which names the input in Windows, and the serial number, by which Windows takes the
/// microphone for the same one each time.
const STRINGS: [&str; 3] = ["Pinnace", "Pinnace", "PINNACEMICROPHONE"];

/// How Windows remembers the microphone, in small letters: its hardware IDs start with it.
pub fn hardware_id() -> String {
    format!(r"usb\vid_{VENDOR:04x}&pid_{PRODUCT:04x}")
}

/// Samples in a packet: USB takes one a millisecond.
const SAMPLES: usize = 48;
const PACKET: u32 = SAMPLES as u32 * 2;

#[rustfmt::skip]
const DEVICE: [u8; 18] = [
    18, 1, 0x00, 0x02, 0, 0, 0, 64,
    VENDOR.to_le_bytes()[0], VENDOR.to_le_bytes()[1], PRODUCT.to_le_bytes()[0], PRODUCT.to_le_bytes()[1],
    0x00, 0x01, 1, 2, 3, 1,
];
/// What a high-speed device would be at full speed: the same.
const QUALIFIER: [u8; 10] = [10, 6, 0x00, 0x02, 0, 0, 0, 64, 1, 0];
#[rustfmt::skip]
const CONFIGURATION: [u8; 100] = [
    9, 2, 100, 0, 2, 1, 0, 0x80, 50,
    // The control interface: a microphone wired straight to the USB stream.
    9, 4, 0, 0, 0, 1, 1, 0, 0,
    9, 0x24, 1, 0x00, 0x01, 30, 0, 1, 1,
    12, 0x24, 2, 1, 0x01, 0x02, 0, 1, 0, 0, 0, 0,
    9, 0x24, 3, 2, 0x01, 0x01, 0, 1, 0,
    // The streaming interface: off (alternate 0), or 48 kHz 16-bit mono, a packet a millisecond (alternate 1).
    9, 4, 1, 0, 0, 1, 2, 0, 0,
    9, 4, 1, 1, 1, 1, 2, 0, 0,
    7, 0x24, 1, 2, 1, 0x01, 0x00,
    11, 0x24, 2, 1, 1, 2, 16, 1, 0x80, 0xBB, 0x00,
    9, 5, 0x81, 0x05, PACKET as u8, 0, 4, 0, 0,
    7, 0x25, 1, 0, 0, 0, 0,
];

/// `USBIP_CMD_UNLINK`, `USBIP_RET_SUBMIT` and `USBIP_RET_UNLINK`; every other request is a `USBIP_CMD_SUBMIT`.
const UNLINK: u32 = 2;
const SUBMITTED: u32 = 3;
const UNLINKED: u32 = 4;
/// Linux' `EPIPE`, a request the device doesn't know, and `ECONNRESET`, a transfer taken back.
const STALLED: i32 = -32;
const TAKEN_BACK: i32 = -104;
/// The number of packets of a transfer that isn't made of any.
const NO_PACKETS: u32 = u32::MAX;

/// Serves the microphone for as long as the host runs, to one controller at a time, on the port it returns.
pub fn start(microphone: Arc<Source<Sound>>) -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    std::thread::Builder::new().name("pinnace-usb".into()).spawn(move || {
        for socket in listener.incoming().flatten() {
            // Pulling the microphone out ends it with an error too.
            if let Err(error) = serve(socket, &microphone) {
                log::info!("The microphone is out: {error}");
            }
        }
    })?;
    Ok(port)
}

fn serve(mut socket: TcpStream, microphone: &Source<Sound>) -> io::Result<()> {
    socket.set_nodelay(true)?;
    // The import request: the protocol's version, the request's code and the bus ID.
    let mut request = [0; 40];
    socket.read_exact(&mut request)?;
    if request[2..4] != [0x80, 0x03] || !request[8..].starts_with(BUS_ID.as_bytes()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut reply = [0; 320];
    reply[..4].copy_from_slice(&[0x01, 0x11, 0x00, 0x03]);
    reply[264..264 + BUS_ID.len()].copy_from_slice(BUS_ID.as_bytes());
    // Bus 1, device 1, high speed.
    for (at, value) in [(296, 1), (300, 1), (304, 3)] {
        put(&mut reply, at, value);
    }
    reply[308..310].copy_from_slice(&VENDOR.to_be_bytes());
    reply[310..312].copy_from_slice(&PRODUCT.to_be_bytes());
    // Device version 1.0, a class of its interfaces' own, configuration 1 of 1, two interfaces.
    reply[312..].copy_from_slice(&[0x01, 0x00, 0, 0, 0, 1, 1, 2]);
    socket.write_all(&reply)?;

    let link = Link {
        state: Mutex::new(State { socket: socket.try_clone()?, waiting: VecDeque::new(), open: true }),
        changed: Condvar::new(),
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            if let Err(error) = link.send_sound(microphone) {
                log::info!("The microphone's sound stopped: {error}");
            }
        });
        let ended = link.answer(socket, microphone);
        link.lock().open = false;
        link.changed.notify_one();
        microphone.set_used(false);
        ended
    })
}

/// One connection of the controller.
struct Link {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    socket: TcpStream,
    /// The sound transfers to be filled, oldest first.
    waiting: VecDeque<Transfer>,
    open: bool,
}

struct Transfer {
    sequence: u32,
    /// Each packet's place in the transfer's buffer: its offset and length.
    packets: Vec<(u32, u32)>,
}

impl Link {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Reads the controller's requests until it hangs up: answers those about the device, and queues those for sound.
    fn answer(&self, mut socket: TcpStream, microphone: &Source<Sound>) -> io::Result<()> {
        loop {
            let mut header = [0; 48];
            socket.read_exact(&mut header)?;
            let sequence = u32_at(&header, 4);
            if u32_at(&header, 0) == UNLINK {
                let mut state = self.lock();
                let before = state.waiting.len();
                state.waiting.retain(|transfer| transfer.sequence != u32_at(&header, 20));
                let status = if state.waiting.len() < before { TAKEN_BACK } else { 0 };
                state.reply(UNLINKED, sequence, status, [0; 3], &[])?;
                continue;
            }
            let length = u32_at(&header, 24);
            // Out of the device (1) or into it, with what it is to take after the header.
            let out = u32_at(&header, 12) == 1;
            socket.read_exact(&mut vec![0; if out { 0 } else { length as usize }])?;
            if u32_at(&header, 16) == 0 {
                let Some(mut data) = control(&header[40..], microphone) else {
                    self.lock().reply(SUBMITTED, sequence, STALLED, [0, 0, NO_PACKETS], &[])?;
                    continue;
                };
                data.truncate(length as usize);
                let moved = if out { data.len() as u32 } else { length };
                self.lock().reply(SUBMITTED, sequence, 0, [moved, 0, NO_PACKETS], &data)?;
                continue;
            }
            let mut packets = vec![0; u32_at(&header, 32) as usize * 16];
            socket.read_exact(&mut packets)?;
            let packets = packets.chunks(16).map(|packet| (u32_at(packet, 0), u32_at(packet, 4))).collect();
            self.lock().waiting.push_back(Transfer { sequence, packets });
            self.changed.notify_one();
        }
    }

    /// Fills each transfer when a real microphone would have: its own length after the one before it.
    fn send_sound(&self, microphone: &Source<Sound>) -> io::Result<()> {
        // SAFETY: a plain call on this thread's own handle. A busy PC would make the recording stutter otherwise.
        if let Err(error) = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) } {
            log::info!("The microphone runs at an ordinary priority: {error}");
        }
        let mut filled = Instant::now();
        loop {
            let (sequence, length) = {
                let state = self
                    .changed
                    .wait_while(self.lock(), |state| state.open && state.waiting.is_empty())
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !state.open {
                    return Ok(());
                }
                (state.waiting[0].sequence, Duration::from_millis(state.waiting[0].packets.len() as u64))
            };
            let now = Instant::now();
            // Behind by a little is caught up with; after a pause the clock starts over.
            let behind = filled + length + Duration::from_millis(100) < now;
            filled = if behind { now } else { filled } + length;
            std::thread::sleep(filled.saturating_duration_since(now));

            let mut state = self.lock();
            // The controller may have taken it back meanwhile.
            let Some(transfer) = state.waiting.pop_front_if(|transfer| transfer.sequence == sequence) else { continue };
            let mut samples = vec![0; transfer.packets.len() * SAMPLES];
            if let Some(sound) = &mut microphone.lock().stream {
                sound.fill(&mut samples);
            }
            let mut data: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            let moved = data.len() as u32;
            for (offset, length) in &transfer.packets {
                data.extend([*offset, *length, PACKET, 0].iter().flat_map(|value| value.to_be_bytes()));
            }
            let packets = transfer.packets.len() as u32;
            // The controller counts frames by the interrupt time in milliseconds: the transfer began that many ago.
            // SAFETY: a plain call.
            let frame = (unsafe { QueryInterruptTime() } / 10_000) as u32;
            state.reply(SUBMITTED, transfer.sequence, 0, [moved, frame.wrapping_sub(packets), packets], &data)?;
        }
    }
}

impl State {
    /// `rest` is the number of bytes moved, the first frame and the number of packets, as `SUBMITTED` tells them.
    fn reply(&mut self, code: u32, sequence: u32, status: i32, rest: [u32; 3], data: &[u8]) -> io::Result<()> {
        let mut reply = vec![0; 48];
        let [moved, frame, packets] = rest;
        for (at, value) in [(0, code), (4, sequence), (20, status as u32), (24, moved), (28, frame), (32, packets)] {
            put(&mut reply, at, value);
        }
        reply.extend(data);
        self.socket.write_all(&reply)
    }
}

/// The answer to a request on the control endpoint, or none for one the device doesn't know. Windows turns the
/// streaming interface to alternate 1 as an app starts recording, and back to 0 as the last one stops.
fn control(setup: &[u8], microphone: &Source<Sound>) -> Option<Vec<u8>> {
    let [kind, request, value, value_high, index, ..] = *setup else { return None };
    match (kind, request) {
        // Descriptors: the device, its configuration, its texts (which start with their languages) and the qualifier.
        (0x80, 6) => match (value_high, value) {
            (1, _) => Some(DEVICE.to_vec()),
            (2, _) => Some(CONFIGURATION.to_vec()),
            (3, 0) => Some(vec![4, 3, 0x09, 0x04]),
            (3, _) => {
                let text = STRINGS.get(value as usize - 1)?;
                let letters = text.encode_utf16().flat_map(u16::to_le_bytes);
                Some([text.len() as u8 * 2 + 2, 3].into_iter().chain(letters).collect())
            }
            (6, _) => Some(QUALIFIER.to_vec()),
            _ => None,
        },
        // The configuration in use and the status of the device, an interface or an endpoint.
        (0x80, 8) => Some(vec![1]),
        (0x80..=0x82, 0) => Some(vec![0, 0]),
        // An interface's alternate, read and set.
        (0x81, 10) => Some(vec![(index == 1 && microphone.lock().used).into()]),
        (0x01, 11) => {
            if index == 1 {
                microphone.set_used(value == 1);
            }
            Some(vec![])
        }
        // The configuration set, an endpoint's halt cleared, and the sampling rate set and read: there is only one.
        (0x00, 9) | (0x02, 1) | (0x22, 1) => Some(vec![]),
        (0xA2, 0x81) => Some(vec![0x80, 0xBB, 0x00]),
        _ => None,
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use opus_rs::{Application, OpusEncoder};

    use super::*;

    /// The controller's end of the connection, once it has the device.
    struct Controller(TcpStream);

    impl Controller {
        fn send(&mut self, values: &[(usize, u32)], rest: &[u8]) {
            let mut request = vec![0; 48];
            values.iter().for_each(|(at, value)| put(&mut request, *at, *value));
            request.splice(40.., rest.iter().copied());
            self.0.write_all(&request).unwrap();
        }

        /// Asks for up to `length` bytes on the control endpoint.
        fn control(&mut self, sequence: u32, length: u32, setup: [u8; 8]) {
            self.send(&[(0, 1), (4, sequence), (12, 1), (24, length), (32, NO_PACKETS)], &setup);
        }

        /// Asks for `packets` milliseconds of sound.
        fn listen(&mut self, sequence: u32, packets: u32) {
            let places = (0..packets).flat_map(|packet| [packet * PACKET, PACKET, 0, 0]);
            let rest: Vec<u8> = [0, 0].into_iter().chain(places).flat_map(u32::to_be_bytes).collect();
            self.send(&[(0, 1), (4, sequence), (12, 1), (16, 1), (24, packets * PACKET), (32, packets)], &rest);
        }

        /// An answer's code, sequence number, status and what follows its header, `length` bytes.
        fn answer(&mut self, length: usize) -> (u32, u32, i32, Vec<u8>) {
            let mut answer = vec![0; 48 + length];
            self.0.read_exact(&mut answer).unwrap();
            let data = answer.split_off(48);
            (u32_at(&answer, 0), u32_at(&answer, 4), u32_at(&answer, 20) as i32, data)
        }
    }

    #[test]
    fn an_app_records_the_sound_of_the_device() {
        let microphone = Source::new();
        let port = start(Arc::clone(&microphone)).unwrap();
        let mut controller = Controller(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap());
        controller.0.set_read_timeout(Some(Duration::from_secs(10))).unwrap();

        // The device is there, and says what it is.
        let mut import = [0; 40];
        import[..4].copy_from_slice(&[0x01, 0x11, 0x80, 0x03]);
        import[8..8 + BUS_ID.len()].copy_from_slice(BUS_ID.as_bytes());
        controller.0.write_all(&import).unwrap();
        let mut device = [0; 320];
        controller.0.read_exact(&mut device).unwrap();
        assert_eq!(u32_at(&device, 4), 0);
        controller.control(1, 100, [0x80, 6, 0, 2, 0, 0, 100, 0]);
        assert_eq!(controller.answer(100), (SUBMITTED, 1, 0, CONFIGURATION.to_vec()));

        // The phone is asked for its sound once an app records.
        let (want, wanted) = mpsc::channel();
        let hold = microphone.claim(move |on| want.send(on).unwrap());
        assert!(wanted.try_recv().is_err());
        controller.control(2, 0, [0x01, 11, 1, 0, 1, 0, 0, 0]);
        assert_eq!(controller.answer(0), (SUBMITTED, 2, 0, vec![]));
        assert_eq!(wanted.recv_timeout(Duration::from_secs(10)), Ok(true));

        // What it sends is what the app records.
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Voip).unwrap();
        for packet in 0..10 {
            let tone: Vec<f32> = (0..480).map(|at| ((packet * 480 + at) as f32 * 0.058).sin() * 0.5).collect();
            let mut payload = [0; 1_000];
            let length = encoder.encode(&tone, 480, &mut payload).unwrap();
            hold.play(&payload[..length], 0);
        }
        controller.listen(3, 50);
        let (code, sequence, status, data) = controller.answer(50 * (PACKET as usize + 16));
        assert_eq!((code, sequence, status), (SUBMITTED, 3, 0));
        let loudest = data[..50 * PACKET as usize].chunks(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).max();
        assert!(loudest > Some(8_000), "{loudest:?}");

        // A transfer taken back is never filled, and the phone may stop once the app does.
        controller.listen(4, 200);
        controller.send(&[(0, UNLINK), (4, 5), (20, 4)], &[0; 8]);
        assert_eq!(controller.answer(0), (UNLINKED, 5, TAKEN_BACK, vec![]));
        controller.control(6, 0, [0x01, 11, 0, 0, 1, 0, 0, 0]);
        assert_eq!(controller.answer(0), (SUBMITTED, 6, 0, vec![]));
        assert_eq!(wanted.recv_timeout(Duration::from_secs(10)), Ok(false));
    }
}

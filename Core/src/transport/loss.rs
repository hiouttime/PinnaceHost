//! What the network loses on the way to a client, for deciding whether forward error correction would pay: not only how
//! much, but how many packets in a row, as correction that makes up for one lost packet does nothing for a run of ten.
//!
//! QUIC tells its congestion controller of each loss, so the counting sits around that.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use quinn::congestion::{Controller, ControllerFactory, ControllerMetrics};
use quinn_proto::RttEstimator;

/// Losses sent this close together count as one run. The first acknowledgement after a gap leaves out the gap's last two
/// packets, which the next one tells of, so a run comes in two parts; and to a correction that covers a picture, two
/// losses this close are one anyway.
const ONE_RUN: Duration = Duration::from_millis(5);

/// The longest run of each count but the last, which takes the rest.
const RUNS: [u64; 5] = [1, 2, 4, 8, 16];

/// How often what was lost is told, when anything was.
const TELL_EVERY: Duration = Duration::from_secs(5);

/// Loss above this share, of at least `LIMITED_PACKETS`, while no more than `LIMITED_QUEUE` waits on the path, looks
/// like a carrier's rate limiter, which drops what is over its rate at once: a link that is merely narrow queues before
/// it drops.
const LIMITED_LOSS: f64 = 0.08;
const LIMITED_PACKETS: u64 = 100;
const LIMITED_QUEUE: Duration = Duration::from_millis(20);

/// What a connection lost. A packet that came so late that QUIC had given it up counts too.
#[derive(Clone, Default)]
struct Losses {
    runs: [u32; RUNS.len() + 1],
    /// The run still going on: when its last packet was sent, and its bytes.
    open: Option<(Instant, u64)>,
}

impl Losses {
    fn add(&mut self, sent: Instant, bytes: u64, packet: u64) {
        match &mut self.open {
            Some((last, run)) if sent.saturating_duration_since(*last) <= ONE_RUN => {
                *last = sent.max(*last);
                *run += bytes;
            }
            _ => {
                self.close(packet);
                self.open = Some((sent, bytes));
            }
        }
    }

    /// Counts the run still going on, of packets of `packet` bytes. Only bytes are known, and nearly all are full ones.
    fn close(&mut self, packet: u64) {
        if let Some((_, bytes)) = self.open.take() {
            let length = bytes.div_ceil(packet);
            self.runs[RUNS.iter().position(|longest| length <= *longest).unwrap_or(RUNS.len())] += 1;
        }
    }
}

/// Makes `inner`'s controllers, each with a count of what its connection lost.
pub(super) struct Counted<F>(pub(super) Arc<F>);

impl<F: ControllerFactory + Send + Sync + 'static> ControllerFactory for Counted<F> {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        let inner = Arc::clone(&self.0).build(now, current_mtu);
        Box::new(Counting { inner, packet: current_mtu.into(), losses: Losses::default() })
    }
}

struct Counting {
    inner: Box<dyn Controller>,
    /// The most bytes a packet holds.
    packet: u64,
    losses: Losses,
}

impl Controller for Counting {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, app_limited: bool, rtt: &RttEstimator) {
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(&mut self, now: Instant, in_flight: u64, app_limited: bool, largest_packet_num_acked: Option<u64>) {
        self.inner.on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, is_persistent_congestion: bool, lost_bytes: u64) {
        // 0 when a router marked packets instead of dropping them.
        if lost_bytes > 0 {
            self.losses.add(sent, lost_bytes, self.packet);
        }
        self.inner.on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.packet = new_mtu.into();
        self.inner.on_mtu_update(new_mtu);
    }

    fn window(&self) -> u64 {
        self.inner.window()
    }

    fn metrics(&self) -> ControllerMetrics {
        self.inner.metrics()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Counting { inner: self.inner.clone_box(), packet: self.packet, losses: self.losses.clone() })
    }

    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

fn looks_limited(lost: u64, sent: u64, queue: Duration) -> bool {
    sent >= LIMITED_PACKETS && lost as f64 > sent as f64 * LIMITED_LOSS && queue <= LIMITED_QUEUE
}

/// Tells what `connection` has lost since it began, whenever that grew, until it closes.
pub(super) async fn tell(connection: quinn::Connection) {
    let (mut told, mut sent) = (0, 0);
    while connection.close_reason().is_none() {
        tokio::time::sleep(TELL_EVERY).await;
        let path = connection.stats().path;
        let (lost_now, sent_now) = (path.lost_packets - told, path.sent_packets - sent);
        (told, sent) = (path.lost_packets, path.sent_packets);
        if lost_now == 0 {
            continue;
        }
        let queue = connection.rtt().saturating_sub(connection.min_rtt());
        if looks_limited(lost_now, sent_now, queue) {
            log::warn!(
                "the path looks rate-limited: lost {lost_now} of {sent_now} packets in {} s with {} ms queued",
                TELL_EVERY.as_secs(),
                queue.as_millis()
            );
        }
        let Ok(counting) = connection.congestion_state().into_any().downcast::<Counting>() else { return };
        let mut losses = counting.losses;
        losses.close(counting.packet);
        let [one, two, four, eight, sixteen, more] = losses.runs;
        log::info!(
            "lost {} of {} packets so far ({:.2}%), in a row: 1 ×{one}, 2 ×{two}, 3–4 ×{four}, 5–8 ×{eight}, \
             9–16 ×{sixteen}, more ×{more}; round trip {} ms",
            path.lost_packets,
            path.sent_packets,
            path.lost_packets as f64 * 100.0 / path.sent_packets.max(1) as f64,
            path.rtt.as_millis(),
        );
    }
}

#[cfg(test)]
mod tests {
    use quinn::congestion::BbrConfig;

    use super::*;

    #[test]
    fn a_limiter_drops_without_a_queue() {
        let ms = Duration::from_millis;
        assert!(looks_limited(450, 1000, ms(1)));
        // A narrow link, a stray loss, and too few packets to tell.
        assert!(!looks_limited(450, 1000, ms(75)));
        assert!(!looks_limited(20, 1000, ms(1)));
        assert!(!looks_limited(30, 60, ms(1)));
    }

    #[test]
    fn a_run_told_in_two_parts_is_one() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let factory = Arc::new(Counted(Arc::new(BbrConfig::default())));
        let mut controller = factory.build(start, 1200);
        // Five in a row: three told of first, the last two by the next acknowledgement.
        controller.on_congestion_event(after(40), after(10), false, 3 * 1200);
        controller.on_congestion_event(after(44), after(11), false, 2 * 1200);
        // One on its own, not full, and a mark that lost nothing.
        controller.on_congestion_event(after(90), after(60), false, 700);
        controller.on_congestion_event(after(91), after(61), false, 0);
        // Twenty, still going on when it is asked.
        controller.on_congestion_event(after(200), after(150), false, 20 * 1200);

        let counting = controller.clone_box().into_any().downcast::<Counting>().expect("the counting controller");
        let mut losses = counting.losses;
        losses.close(counting.packet);
        assert_eq!(losses.runs, [1, 0, 0, 1, 0, 1]);
    }
}

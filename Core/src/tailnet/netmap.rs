//! The control loop: keeping the map session up, applying netmaps and advertising our endpoints.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use super::control::{ControlSession, EndpointType, NetMapSnapshot, WireNode};
use super::derp::{self, DerpRegion};
use super::peer::PeerSlot;
use super::{ANSWER_TIMEOUT, Error, PROBE_COOLDOWN, Problem, TailnetNode, TailnetStatus, devices_online, peers_from_overlay};
use crate::transport::link::changes;

impl TailnetNode {
    pub(super) async fn run_control_loop(self: Arc<Self>) {
        let mut backoff = Duration::from_secs(1);
        let mut changes = changes();
        loop {
            // Whatever a session waits for, it waits for on the network it began on.
            let Err(err) = tokio::select! {
                ended = self.run_single_control_session() => ended,
                _ = changes.changed() => {
                    log::info!("Tailnet control: the network changed");
                    continue;
                }
            };
            // A session that brought a netmap worked: the waits start over.
            if self.status_tx.borrow().connected {
                backoff = Duration::from_secs(1);
            }
            log::warn!("Tailnet control session ended: {err}");
            self.status_tx.send_modify(|s| {
                s.connected = false;
                s.problem = Some(Problem::from(&err));
            });
            if matches!(err, Error::Auth(_)) {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(backoff) => {}
                () = self.netmap_wanted.notified() => {}
                _ = changes.changed() => {}
            }
            backoff = (backoff * 2).min(Duration::from_secs(15));
        }
    }

    async fn run_single_control_session(&self) -> Result<Infallible, Error> {
        let (persisted, machine_key, node_pub, disco_pub) = {
            let st = self.lock_overlay();
            (
                st.persisted.clone(),
                st.persisted.machine_key()?,
                self.node_key.public_bytes(),
                self.disco_key.public_bytes(),
            )
        };

        let opened = async {
            let control = ControlSession::connect(&persisted.control_url, &machine_key).await?;
            let stream = control.open_map_stream(&persisted, &node_pub, &disco_pub).await?;
            Ok::<_, Error>((control, stream))
        };
        let (control, mut stream) = tokio::time::timeout(ANSWER_TIMEOUT, opened).await.map_err(|_| unanswered())??;
        let mut netmap = NetMapSnapshot::default();
        let mut first = true;

        loop {
            tokio::select! {
                () = self.map_update_notify.notified(), if !first => self.advertise(&control).await?,
                next_msg = stream.next() => {
                    let msg = next_msg?;
                    if msg.node.as_ref().is_some_and(WireNode::lapsed) {
                        return Err(Error::Auth(Problem::KeyExpired));
                    }
                    let is_keep_alive = msg.keep_alive;
                    netmap.apply(msg);
                    if is_keep_alive && !first {
                        continue;
                    }
                    let need_update = self.apply_netmap_snapshot(&netmap);
                    if first || need_update {
                        if first {
                            log::info!("Tailnet: netmap in, {} peers", netmap.peers.len());
                        }
                        first = false;
                        self.netcheck_notify.notify_one();
                        self.advertise(&control).await?;
                        self.netmap_ready.notify_waiters();
                    }
                }
            }
        }
    }

    /// Tells the control server our disco key, endpoints and home DERP region. No answer is an error, as the connection
    /// is dead then; a refusal is only logged.
    async fn advertise(&self, control: &ControlSession) -> Result<(), Error> {
        let (state, endpoints, home_derp, home_name) = {
            let st = self.lock_overlay();
            let home = *st.preferred_derp.borrow();
            (st.persisted.clone(), st.advertised(), home, st.derp_map.region_name(home))
        };
        let mapped: Vec<SocketAddr> =
            endpoints.iter().filter(|(_, kind)| *kind != EndpointType::Local).map(|(ep, _)| *ep).collect();
        log::info!(
            "Tailnet: advertising {} local endpoints and the mappings {mapped:?}, home DERP {home_name}",
            endpoints.len() - mapped.len()
        );
        let (node_pub, disco_pub) = (self.node_key.public_bytes(), self.disco_key.public_bytes());
        let sent = control.send_map_update(&state, &node_pub, &disco_pub, &endpoints, home_derp);
        if let Err(err) = tokio::time::timeout(ANSWER_TIMEOUT, sent).await.map_err(|_| unanswered())? {
            log::warn!("Tailnet: advertising failed: {err}");
        }
        Ok(())
    }

    pub(super) fn apply_netmap_snapshot(&self, snap: &NetMapSnapshot) -> bool {
        let pref = snap.pick_preferred_derp();
        let relay_candidates = snap.candidate_relay_keys();
        let mut guard = self.lock_overlay();
        let st = &mut *guard;
        let prev_pref = *st.preferred_derp.borrow();
        let prev_peers = peers_from_overlay(st);
        if snap.self_user_id != 0 {
            st.self_user_id = snap.self_user_id;
        }
        let state_changed = st.persisted.absorb(snap);
        let derp_map_changed = !snap.derp_map.regions.is_empty() && st.derp_map != snap.derp_map;
        if derp_map_changed {
            // The regions that stay as they are keep their connections.
            let old = std::mem::replace(&mut st.derp_map, snap.derp_map.clone());
            st.derp_clients.retain(|id, _| old.regions.get(id) == st.derp_map.regions.get(id));
            for (id, region) in &st.derp_map.regions {
                st.derp_clients.entry(*id).or_insert_with(|| {
                    let home = st.preferred_derp.subscribe();
                    derp::spawn_region(region.clone(), self.node_key.clone(), home, self.derp_tx.clone())
                });
            }
        }
        // The home `netcheck` measured stays while the map lets us home there; the map's pick stands in until then.
        let homeable = st.derp_map.regions.get(&prev_pref).is_some_and(DerpRegion::homeable);
        let home_changed = pref != 0 && pref != prev_pref && !homeable;
        if home_changed {
            log::info!("Tailnet home DERP: {pref}, from the map until the regions are measured");
            st.preferred_derp.send_replace(pref);
            st.home_measured = false;
        }
        st.relay_candidates = relay_candidates;

        // Sync peers preserving active WireGuard sessions & verified Disco/Relay UDP paths.
        let mut active_keys = std::collections::HashSet::with_capacity(snap.peers.len());
        st.by_disco.clear();
        st.by_ip.clear();

        for info in snap.peers.values() {
            active_keys.insert(info.node_key);
            if info.disco_key != [0u8; 32] {
                st.by_disco.insert(info.disco_key, info.node_key);
            }
            if let Some(v4) = info.ipv4 {
                st.by_ip.insert(IpAddr::V4(v4), info.node_key);
            }
            if let Some(v6) = info.ipv6 {
                st.by_ip.insert(IpAddr::V6(v6), info.node_key);
            }
            // The control server's list is the peer's endpoints; what its CallMeMaybe gave is kept apart in
            // `call_endpoints`.
            if let Some(existing) = st.peers.get_mut(&info.node_key) {
                if info.endpoints != existing.info.endpoints || info.home_derp != existing.info.home_derp {
                    existing.probe_gap = PROBE_COOLDOWN;
                }
                if info.online != existing.info.online {
                    log::info!("Tailnet: {} is {}", info.name, info.presence());
                }
                if info.home_derp != existing.info.home_derp {
                    log::info!("Tailnet: {}'s home DERP is {}", info.name, snap.derp_map.region_name(info.home_derp));
                }
                existing.info = info.clone();
            } else {
                let slot = PeerSlot::new(self.node_key.clone(), info.clone(), st.lan.clone());
                st.peers.insert(info.node_key, slot);
            }
        }
        st.peers.retain(|k, _| active_keys.contains(k));

        let peers_changed = peers_from_overlay(st) != prev_peers;
        let status = TailnetStatus {
            connected: true,
            account: st.persisted.account_display(),
            ipv4: st.persisted.ipv4.map_or_else(String::new, |ip| ip.to_string()),
            devices_online: devices_online(st),
            problem: None,
        };
        drop(guard);

        self.status_tx.send_if_modified(|cur| {
            let changed = state_changed || peers_changed || *cur != status;
            *cur = status;
            changed
        });
        home_changed || derp_map_changed
    }
}

fn unanswered() -> Error {
    Error::Protocol(format!("the control server didn't answer within {} s", ANSWER_TIMEOUT.as_secs()))
}

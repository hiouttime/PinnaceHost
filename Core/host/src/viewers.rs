//! The sessions on a host's stage and the one operating it. The others watch: two devices operating at once would fight
//! over the pointer and the window shown.

use std::collections::HashMap;

use pinnace_protocol::codec::Controller;

use crate::session::Tell;

/// A session on the stage. `own` is what the platform keeps of it.
pub struct Viewer<E, T = ()> {
    /// Its device's key and name.
    pub key: String,
    pub name: String,
    pub tell: Tell<E>,
    pub own: T,
}

pub struct Viewers<E, T = ()> {
    sessions: HashMap<u64, Viewer<E, T>>,
    operating: Option<u64>,
}

impl<E, T> Default for Viewers<E, T> {
    fn default() -> Self {
        Viewers { sessions: HashMap::new(), operating: None }
    }
}

impl<E, T> Viewers<E, T> {
    /// Adds session `id`. With `operate` it operates the host from now on, which the others hear at once and it with
    /// what this returns.
    pub fn join(&mut self, id: u64, viewer: Viewer<E, T>, operate: bool) -> Controller {
        self.sessions.insert(id, viewer);
        if operate && self.operating.replace(id) != Some(id) {
            self.announce(Some(id));
        }
        self.seen_by(id)
    }

    /// Takes session `id` off; the others hear when it was the operating one.
    pub fn leave(&mut self, id: u64) -> Option<Viewer<E, T>> {
        let viewer = self.sessions.remove(&id)?;
        if self.operating.take_if(|operating| *operating == id).is_some() {
            self.announce(None);
        }
        Some(viewer)
    }

    /// Makes session `id` the operating one, which every session hears.
    pub fn take_control(&mut self, id: u64) {
        if self.sessions.contains_key(&id) && self.operating.replace(id) != Some(id) {
            self.announce(None);
        }
    }

    /// Takes every session off, as when someone at the host ends them.
    pub fn clear(&mut self) -> Vec<Viewer<E, T>> {
        self.operating = None;
        self.sessions.drain().map(|(_, viewer)| viewer).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Viewer<E, T>> {
        self.sessions.values()
    }

    pub fn get(&self, id: u64) -> Option<&Viewer<E, T>> {
        self.sessions.get(&id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Viewer<E, T>> {
        self.sessions.get_mut(&id)
    }

    pub fn operating_id(&self) -> Option<u64> {
        self.operating
    }

    pub fn operating(&self) -> Option<&Viewer<E, T>> {
        self.sessions.get(&self.operating?)
    }

    /// The device operating the host, for `hello`: `None` when none does, or it is the device of `key` itself, as after
    /// a dropped connection.
    pub fn operating_name(&self, key: &str) -> Option<String> {
        self.operating().filter(|viewer| viewer.key != key).map(|viewer| viewer.name.clone())
    }

    fn announce(&self, quiet: Option<u64>) {
        for (&id, viewer) in &self.sessions {
            if Some(id) != quiet {
                viewer.tell.controller(self.seen_by(id));
            }
        }
    }

    fn seen_by(&self, id: u64) -> Controller {
        match (self.operating, self.operating()) {
            (Some(operating), _) if operating == id => Controller::You {},
            (_, Some(viewer)) => Controller::Other { name: viewer.name.clone() },
            _ => Controller::Nobody {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Told;
    use tokio::sync::mpsc::UnboundedReceiver;

    fn viewer(name: &str) -> (Viewer<()>, UnboundedReceiver<Told<()>>) {
        let (tell, told) = Tell::channel();
        (Viewer { key: format!("{name}-key"), name: name.into(), tell, own: () }, told)
    }

    fn heard(told: &mut UnboundedReceiver<Told<()>>) -> Option<Controller> {
        match told.try_recv() {
            Ok(Told::Controller(controller)) => Some(controller),
            _ => None,
        }
    }

    #[test]
    fn one_session_operates_and_the_others_hear_who() {
        let mut viewers = Viewers::default();
        let (phone, mut phone_told) = viewer("Phone");
        let (tablet, mut tablet_told) = viewer("Tablet");
        assert_eq!(viewers.join(1, phone, true), Controller::You {});
        assert_eq!(viewers.join(2, tablet, false), Controller::Other { name: "Phone".into() });
        assert_eq!((heard(&mut phone_told), heard(&mut tablet_told)), (None, None));
        viewers.take_control(2);
        assert_eq!(heard(&mut phone_told), Some(Controller::Other { name: "Tablet".into() }));
        assert_eq!(heard(&mut tablet_told), Some(Controller::You {}));
        assert_eq!(viewers.operating_name("Phone-key"), Some("Tablet".into()));
        assert_eq!(viewers.operating_name("Tablet-key"), None);
        viewers.leave(2);
        assert_eq!(heard(&mut phone_told), Some(Controller::Nobody {}));
    }
}

//! One MQTT connection for the whole board. The sound and each HDMI port are parts of it: each
//! gets a `Link` to publish and subscribe with, and the messages of its own subscriptions.
//!
//! MQTT allows one last will per connection: it marks the board offline. Home Assistant
//! entities of every part list that availability topic, so all of them go unavailable when
//! MediaDeck stops or loses the broker.

use crate::domain::problems::Problem;
use crate::domain::settings::Mqtt;
use rumqttc::{AsyncClient, Event, Outgoing, Packet, QoS};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// Messages that may wait in the client before a publish waits for room.
const QUEUE: usize = 256;
/// How long "offline" and the goodbye may take to reach the broker when MQTT is turned off.
const GOODBYE: std::time::Duration = std::time::Duration::from_secs(2);

/// What a part hears from the connection.
#[derive(Clone, Debug)]
pub enum Note {
    /// Connected to this broker ("host:port"). Subscriptions are back; announce again.
    Connected(String),
    /// No broker now, and why.
    Lost(Problem),
    /// MQTT is turned off: no broker, and nothing wrong.
    Off,
    /// A message for one of the part's subscriptions.
    Message { topic: String, payload: Vec<u8>, retain: bool },
}

/// The connection, shared by every part.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

struct Inner {
    client_id: String,
    availability: String,
    client: Mutex<Option<AsyncClient>>,
    parts: Mutex<BTreeMap<u64, UnboundedSender<Note>>>,
    filters: Mutex<Filters>,
    /// The last thing every part was told, for parts that join later.
    last: Mutex<Option<Note>>,
    next_part: AtomicU64,
}

/// One part's way to the broker.
#[derive(Clone)]
pub struct Link {
    inner: Arc<Inner>,
    part: u64,
}

impl Hub {
    /// `availability`: the board's topic, "offline" by last will and "online" once connected.
    pub fn new(client_id: &str, availability: &str) -> Hub {
        let inner = Inner {
            client_id: client_id.into(),
            availability: availability.into(),
            client: Mutex::default(),
            parts: Mutex::default(),
            filters: Mutex::default(),
            last: Mutex::default(),
            next_part: AtomicU64::new(0),
        };
        Hub { inner: Arc::new(inner) }
    }

    /// The board's availability topic.
    pub fn availability(&self) -> &str {
        &self.inner.availability
    }

    /// A new part. It hears at once whether the board is connected.
    pub fn join(&self) -> (Link, UnboundedReceiver<Note>) {
        let (tx, rx) = unbounded_channel();
        let part = self.inner.next_part.fetch_add(1, Ordering::Relaxed);
        if let Some(note) = self.inner.last.lock().unwrap().clone() {
            let _ = tx.send(note);
        }
        self.inner.parts.lock().unwrap().insert(part, tx);
        (Link { inner: self.inner.clone(), part }, rx)
    }

    /// Find the broker and stay connected until `stop` completes. Then the board says it is
    /// offline, so its Home Assistant entities show as unavailable and stay, and every part
    /// hears `Off`. Returns at once when MQTT is off.
    pub async fn run(self, configured: Mqtt, stop: impl Future<Output = ()>) {
        tokio::pin!(stop);
        let inner = &self.inner;
        let found = tokio::select! {
            m = crate::mqtt::connection::broker(&configured, |p| inner.tell(Note::Lost(p))) => m,
            _ = &mut stop => None,
        };
        if let Some(mqtt) = found {
            self.connected(&mqtt, &mut stop).await;
        }
        self.clear();
    }

    /// No connection, and every part hears it is off.
    pub fn clear(&self) {
        *self.inner.client.lock().unwrap() = None;
        self.inner.tell(Note::Off);
    }

    async fn connected(&self, mqtt: &Mqtt, stop: &mut std::pin::Pin<&mut impl Future<Output = ()>>) {
        let inner = &self.inner;
        let options = crate::mqtt::connection::options(&inner.client_id, mqtt, &inner.availability);
        let (client, mut events) = AsyncClient::new(options, QUEUE);
        *inner.client.lock().unwrap() = Some(client.clone());
        let broker = format!("{}:{}", mqtt.host, mqtt.port);
        loop {
            let event = tokio::select! {
                e = events.poll() => e,
                _ = stop.as_mut() => break,
            };
            match event {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    log::info!("mqtt connected to {broker}");
                    // Own task: publishing waits for room in the queue that only this loop empties.
                    let (client, filters, topic) =
                        (client.clone(), inner.filters.lock().unwrap().all(), inner.availability.clone());
                    tokio::spawn(async move {
                        for filter in filters {
                            let _ = client.subscribe(filter, QoS::AtLeastOnce).await;
                        }
                        let _ = client.publish(topic, QoS::AtLeastOnce, true, "online").await;
                    });
                    inner.tell(Note::Connected(broker.clone()));
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    let note = Note::Message { topic: p.topic.clone(), payload: p.payload.to_vec(), retain: p.retain };
                    let parts = inner.filters.lock().unwrap().parts_for(&p.topic);
                    for part in parts {
                        inner.send(part, note.clone());
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    log::debug!("mqtt: {e}");
                    let (problem, retry) = crate::mqtt::connection::failure(&e, mqtt);
                    inner.tell(Note::Lost(problem));
                    tokio::select! {
                        _ = tokio::time::sleep(retry) => {}
                        _ = stop.as_mut() => return,
                    }
                }
            }
        }
        // Turned off: "offline" first, as the last will would say, then a clean goodbye.
        *inner.client.lock().unwrap() = None;
        let goodbye = async {
            let _ = client.try_publish(inner.availability.clone(), QoS::AtLeastOnce, true, "offline");
            let _ = client.try_disconnect();
            loop {
                match events.poll().await {
                    Ok(Event::Outgoing(Outgoing::Disconnect)) | Err(_) => return,
                    Ok(_) => {}
                }
            }
        };
        if tokio::time::timeout(GOODBYE, goodbye).await.is_err() {
            log::debug!("mqtt: the broker did not take the goodbye in time");
        }
        log::info!("mqtt disconnected from {broker}");
    }
}

impl Inner {
    /// Tell every part, and remember it for parts that join later.
    fn tell(&self, note: Note) {
        *self.last.lock().unwrap() = Some(note.clone());
        let parts: Vec<u64> = self.parts.lock().unwrap().keys().copied().collect();
        for part in parts {
            self.send(part, note.clone());
        }
    }

    /// A part whose receiver is gone (its task stopped) leaves.
    fn send(&self, part: u64, note: Note) {
        let gone = self.parts.lock().unwrap().get(&part).is_some_and(|tx| tx.send(note).is_err());
        if gone {
            self.leave(part);
        }
    }

    fn leave(&self, part: u64) {
        self.parts.lock().unwrap().remove(&part);
        let unused = self.filters.lock().unwrap().drop_part(part);
        self.unsubscribe_all(unused);
    }

    fn client(&self) -> Option<AsyncClient> {
        self.client.lock().unwrap().clone()
    }

    fn unsubscribe_all(&self, filters: Vec<String>) {
        let Some(client) = self.client() else { return };
        if filters.is_empty() {
            return;
        }
        tokio::spawn(async move {
            for filter in filters {
                let _ = client.unsubscribe(filter).await;
            }
        });
    }
}

impl Link {
    /// Publish; dropped when there is no connection yet.
    pub async fn publish(&self, topic: impl Into<String>, qos: QoS, retain: bool, payload: impl Into<Vec<u8>>) {
        if let Some(client) = self.inner.client() {
            let _ = client.publish(topic, qos, retain, payload).await;
        }
    }

    /// Subscribe. The broker sends the retained messages again even when another part already
    /// has the same subscription.
    pub async fn subscribe(&self, filter: impl Into<String>, qos: QoS) {
        let filter = filter.into();
        self.inner.filters.lock().unwrap().add(self.part, &filter);
        if let Some(client) = self.inner.client() {
            let _ = client.subscribe(filter, qos).await;
        }
    }

    /// Unsubscribe; the broker is told only when no other part needs the subscription.
    pub async fn unsubscribe(&self, filter: impl Into<String>) {
        let filter = filter.into();
        let unused = self.inner.filters.lock().unwrap().remove(self.part, &filter);
        if let (true, Some(client)) = (unused, self.inner.client()) {
            let _ = client.unsubscribe(filter).await;
        }
    }

    /// The part is done: its subscriptions end and it hears nothing more.
    pub fn leave(&self) {
        self.inner.leave(self.part);
    }
}

/// Which parts need which subscription.
#[derive(Default)]
struct Filters(BTreeMap<String, BTreeSet<u64>>);

impl Filters {
    fn add(&mut self, part: u64, filter: &str) {
        self.0.entry(filter.to_string()).or_default().insert(part);
    }

    /// True when no part needs the filter any more.
    fn remove(&mut self, part: u64, filter: &str) -> bool {
        let Some(parts) = self.0.get_mut(filter) else { return false };
        parts.remove(&part);
        let unused = parts.is_empty();
        if unused {
            self.0.remove(filter);
        }
        unused
    }

    /// Remove a part; the filters no part needs any more.
    fn drop_part(&mut self, part: u64) -> Vec<String> {
        let mine: Vec<String> = self.0.iter().filter(|(_, p)| p.contains(&part)).map(|(f, _)| f.clone()).collect();
        mine.into_iter().filter(|f| self.remove(part, f)).collect()
    }

    fn parts_for(&self, topic: &str) -> BTreeSet<u64> {
        self.0.iter().filter(|(f, _)| matches(f, topic)).flat_map(|(_, p)| p.iter().copied()).collect()
    }

    fn all(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }
}

/// An MQTT topic filter matches a topic: `+` is one level, `#` the rest (and the level above).
fn matches(filter: &str, topic: &str) -> bool {
    let (mut f, mut t) = (filter.split('/'), topic.split('/'));
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_match_like_a_broker() {
        assert!(matches("a/+/c", "a/b/c"));
        assert!(matches("a/#", "a/b/c"));
        assert!(matches("a/#", "a"));
        assert!(!matches("a/+", "a/b/c"));
        assert!(!matches("a/b", "a/c"));
    }

    #[test]
    fn a_shared_subscription_ends_with_its_last_part() {
        let mut f = Filters::default();
        f.add(1, "peers/+");
        f.add(2, "peers/+");
        f.add(2, "tv2/cmd");
        assert_eq!(f.parts_for("peers/x"), BTreeSet::from([1, 2]));
        assert!(!f.remove(1, "peers/+"), "part 2 still needs it");
        assert_eq!(f.drop_part(2), vec!["peers/+".to_string(), "tv2/cmd".to_string()]);
        assert!(f.all().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_part_that_joins_late_hears_the_state() {
        let hub = Hub::new("board", "mediadeck/board/availability");
        hub.inner.tell(Note::Connected("broker:1883".into()));
        let (_link, mut notes) = hub.join();
        assert!(matches!(notes.recv().await, Some(Note::Connected(b)) if b == "broker:1883"));
    }
}

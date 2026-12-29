//! A small MQTT 3.1.1 broker for the whole-program tests, on its own thread: connect with a
//! last will, subscribe with wildcards, retained messages, publish at QoS 0 and 1, ping and
//! disconnect. Deliveries go out at QoS 0. The test reads the retained topics and publishes as
//! Home Assistant would.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

const CONNECT: u8 = 1;
const PUBLISH: u8 = 3;
const SUBSCRIBE: u8 = 8;
const UNSUBSCRIBE: u8 = 10;
const PINGREQ: u8 = 12;
const DISCONNECT: u8 = 14;
const CONNACK: [u8; 4] = [0x20, 0x02, 0x00, 0x00];
const PINGRESP: [u8; 2] = [0xd0, 0x00];
const PUBACK: u8 = 0x40;
const SUBACK: u8 = 0x90;
const UNSUBACK: u8 = 0xb0;
const WILL_FLAG: u8 = 0x04;
const WILL_RETAIN: u8 = 0x20;
const PASSWORD_FLAG: u8 = 0x40;
const USERNAME_FLAG: u8 = 0x80;
const RETAIN_BIT: u8 = 0x01;
const QOS_BITS: u8 = 0x06;
const GRANTED_QOS_0: u8 = 0;
/// Remaining length: 7 bits per byte, high bit set while more follow.
const LENGTH_MORE: u8 = 0x80;
const LENGTH_BITS: u8 = 0x7f;

/// A message as it reached the broker.
struct Message {
    topic: String,
    payload: String,
    retain: bool,
}

#[derive(Default)]
struct State {
    retained: BTreeMap<String, String>,
    clients: HashMap<u64, Client>,
    next_client: u64,
}

struct Client {
    to_client: UnboundedSender<Vec<u8>>,
    filters: Vec<String>,
}

pub struct Broker {
    port: u16,
    state: Arc<Mutex<State>>,
}

impl Broker {
    pub fn start() -> Broker {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let listener = TcpListener::from_std(listener).unwrap();
                while let Ok((socket, _)) = listener.accept().await {
                    tokio::spawn(serve(socket, shared.clone()));
                }
            });
        });
        Broker { port, state }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Clients connected now.
    pub fn connections(&self) -> usize {
        self.state.lock().unwrap().clients.len()
    }

    pub fn retained(&self, topic: &str) -> Option<String> {
        self.state.lock().unwrap().retained.get(topic).cloned()
    }

    /// Retained topics that match an MQTT filter.
    pub fn retained_topics(&self, filter: &str) -> Vec<String> {
        self.state.lock().unwrap().retained.keys().filter(|t| matches(filter, t)).cloned().collect()
    }

    /// Publish as another client, such as Home Assistant.
    pub fn publish(&self, topic: &str, payload: &str) {
        route(&mut self.state.lock().unwrap(), Message { topic: topic.into(), payload: payload.into(), retain: false });
    }
}

/// Keep a retained message and deliver it.
fn route(state: &mut State, message: Message) {
    if message.retain {
        if message.payload.is_empty() {
            state.retained.remove(&message.topic);
        } else {
            state.retained.insert(message.topic.clone(), message.payload.clone());
        }
    }
    let packet = publish_packet(&message.topic, &message.payload, false);
    for client in state.clients.values() {
        if client.filters.iter().any(|f| matches(f, &message.topic)) {
            let _ = client.to_client.send(packet.clone());
        }
    }
}

async fn serve(socket: TcpStream, state: Arc<Mutex<State>>) {
    let (mut reader, mut writer) = socket.into_split();
    let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                return;
            }
        }
    });
    let id = {
        let mut s = state.lock().unwrap();
        s.next_client += 1;
        s.next_client
    };
    let mut will: Option<Message> = None;
    let mut clean = false;
    while let Some((kind, flags, body)) = read_packet(&mut reader).await {
        let mut body = Body(&body);
        match kind {
            CONNECT => {
                will = connect(&mut body);
                state.lock().unwrap().clients.insert(id, Client { to_client: tx.clone(), filters: Vec::new() });
                let _ = tx.send(CONNACK.to_vec());
            }
            PUBLISH => {
                let topic = body.string();
                let qos = (flags & QOS_BITS) >> 1;
                let packet_id = if qos > 0 { Some(body.u16()) } else { None };
                let payload = String::from_utf8_lossy(body.rest()).to_string();
                route(&mut state.lock().unwrap(), Message { topic, payload, retain: flags & RETAIN_BIT != 0 });
                if let Some(pid) = packet_id {
                    let _ = tx.send([PUBACK, 2].iter().chain(&pid.to_be_bytes()).copied().collect());
                }
            }
            SUBSCRIBE => {
                let packet_id = body.u16();
                let mut filters = Vec::new();
                while !body.0.is_empty() {
                    filters.push(body.string());
                    body.byte(); // requested QoS
                }
                let mut ack = vec![SUBACK, 2 + filters.len() as u8];
                ack.extend(packet_id.to_be_bytes());
                ack.extend(filters.iter().map(|_| GRANTED_QOS_0));
                let _ = tx.send(ack);
                let mut s = state.lock().unwrap();
                // Retained messages for the new filters, marked as retained.
                for (topic, payload) in &s.retained {
                    if filters.iter().any(|f| matches(f, topic)) {
                        let _ = tx.send(publish_packet(topic, payload, true));
                    }
                }
                if let Some(client) = s.clients.get_mut(&id) {
                    client.filters.extend(filters);
                }
            }
            UNSUBSCRIBE => {
                let packet_id = body.u16();
                let mut gone = Vec::new();
                while !body.0.is_empty() {
                    gone.push(body.string());
                }
                if let Some(client) = state.lock().unwrap().clients.get_mut(&id) {
                    client.filters.retain(|f| !gone.contains(f));
                }
                let _ = tx.send([UNSUBACK, 2].iter().chain(&packet_id.to_be_bytes()).copied().collect());
            }
            PINGREQ => {
                let _ = tx.send(PINGRESP.to_vec());
            }
            DISCONNECT => {
                clean = true;
                break;
            }
            _ => {}
        }
    }
    let mut s = state.lock().unwrap();
    s.clients.remove(&id);
    // Dropped without saying goodbye: the last will goes out.
    if let (false, Some(will)) = (clean, will) {
        route(&mut s, will);
    }
}

/// The CONNECT body; the last will, if any.
fn connect(body: &mut Body) -> Option<Message> {
    body.string(); // protocol name
    body.byte(); // protocol level
    let flags = body.byte();
    body.u16(); // keep alive
    body.string(); // client id
    let will = (flags & WILL_FLAG != 0).then(|| {
        let topic = body.string();
        let payload = String::from_utf8_lossy(&body.bytes()).to_string();
        Message { topic, payload, retain: flags & WILL_RETAIN != 0 }
    });
    if flags & USERNAME_FLAG != 0 {
        body.string();
    }
    if flags & PASSWORD_FLAG != 0 {
        body.bytes();
    }
    will
}

async fn read_packet(reader: &mut tokio::net::tcp::OwnedReadHalf) -> Option<(u8, u8, Vec<u8>)> {
    let first = reader.read_u8().await.ok()?;
    let (mut length, mut shift) = (0usize, 0);
    loop {
        let b = reader.read_u8().await.ok()?;
        length |= usize::from(b & LENGTH_BITS) << shift;
        if b & LENGTH_MORE == 0 {
            break;
        }
        shift += 7;
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await.ok()?;
    Some((first >> 4, first & 0x0f, body))
}

fn publish_packet(topic: &str, payload: &str, retain: bool) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend((topic.len() as u16).to_be_bytes());
    body.extend(topic.as_bytes());
    body.extend(payload.as_bytes());
    let mut packet = vec![(PUBLISH << 4) | u8::from(retain)];
    let mut length = body.len();
    loop {
        let mut b = (length % 128) as u8;
        length /= 128;
        if length > 0 {
            b |= LENGTH_MORE;
        }
        packet.push(b);
        if length == 0 {
            break;
        }
    }
    packet.extend(body);
    packet
}

/// Reads the fields of a packet body.
struct Body<'a>(&'a [u8]);

impl Body<'_> {
    fn byte(&mut self) -> u8 {
        let b = self.0.first().copied().unwrap_or_default();
        self.0 = self.0.get(1..).unwrap_or_default();
        b
    }

    fn u16(&mut self) -> u16 {
        u16::from_be_bytes([self.byte(), self.byte()])
    }

    fn bytes(&mut self) -> Vec<u8> {
        let n = usize::from(self.u16()).min(self.0.len());
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        head.to_vec()
    }

    fn string(&mut self) -> String {
        String::from_utf8_lossy(&self.bytes()).to_string()
    }

    fn rest(&mut self) -> &[u8] {
        std::mem::take(&mut self.0)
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

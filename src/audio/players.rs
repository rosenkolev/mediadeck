//! The players at run time. Each has its own sound owner, status and outputs kept open
//! between streams, so players do not affect each other. `Players` also keeps what all of them
//! share: when outputs moved, since when nothing plays, and the stream counters.

use crate::audio::app::{NetworkPlayback, OutputStatus, Source, Stream};
use crate::audio::group::{OutputGroup, LINGER};
use crate::audio::player::{NetState, OutputArbiter};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default, Serialize)]
pub struct PlayerStatus {
    pub stream: Option<Stream>,
    /// DLNA / Home Assistant playback.
    pub network: Option<NetworkPlayback>,
    /// Live state of each output while a stream plays.
    pub outputs: Vec<OutputStatus>,
}

pub struct Player {
    pub id: String,
    /// Who plays on this player: the latest source wins.
    pub output: OutputArbiter,
    pub status: Mutex<PlayerStatus>,
    /// The DLNA stream of this player.
    pub net: Arc<NetState>,
    /// Outputs kept open (playing silence) between streams, with their parking number.
    parked: Mutex<Option<(u64, OutputGroup)>>,
    park_seq: AtomicU64,
}

impl Player {
    fn new(id: &str) -> Player {
        Player {
            id: id.into(),
            output: OutputArbiter::default(),
            status: Mutex::new(PlayerStatus::default()),
            net: Arc::new(NetState::default()),
            parked: Mutex::new(None),
            park_seq: AtomicU64::new(0),
        }
    }

    /// A stream ended: keep its outputs open, playing silence, so the next stream (the
    /// next song, the phone resuming) starts without the click of a card powering up.
    /// They close after `LINGER` if nothing takes them over.
    pub fn park_outputs(self: &Arc<Self>, group: OutputGroup) {
        if group.is_empty() || !group.park() {
            group.close(false);
            return;
        }
        let id = self.park_seq.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some((_, old)) = self.parked.lock().unwrap().replace((id, group)) {
            old.close(false);
        }
        let player = self.clone();
        let _ = std::thread::Builder::new().name("park".into()).spawn(move || {
            std::thread::sleep(LINGER);
            let expired = {
                let mut p = player.parked.lock().unwrap();
                if p.as_ref().map(|(i, _)| *i) == Some(id) {
                    p.take()
                } else {
                    None
                }
            };
            if let Some((_, g)) = expired {
                g.close(false);
            }
        });
    }

    /// The parked outputs, if they suit a stream of this format.
    pub fn take_parked(&self, rate: u32, channels: u32, gen: u64, latency_ms: u32) -> Option<OutputGroup> {
        let mut p = self.parked.lock().unwrap();
        if p.as_ref().is_some_and(|(_, g)| g.compatible(rate, channels, gen, latency_ms) && g.alive()) {
            p.take().map(|(_, g)| g)
        } else {
            None
        }
    }

    /// Close the parked outputs (in the background), so another stream can open the cards.
    pub fn evict_parked(&self) {
        if let Some((_, g)) = self.parked.lock().unwrap().take() {
            let _ = std::thread::Builder::new().name("unpark".into()).spawn(move || g.close(false));
        }
    }

    pub fn parked(&self) -> bool {
        self.parked.lock().unwrap().is_some()
    }
}

/// What every stream counts, for the web page.
#[derive(Default, Serialize)]
pub struct Stats {
    pub packets: AtomicU64,
    pub decode_errors: AtomicU64,
    pub underruns: AtomicU64,
}

/// All players by id. A player is made the first time it is asked for, and kept: a group
/// that comes back gets its old state.
pub struct Players {
    all: Mutex<BTreeMap<String, Arc<Player>>>,
    /// Bumped when outputs move between players; running streams reopen their outputs.
    generation: AtomicU64,
    /// Unix seconds since every player went idle (0: something plays).
    idle_since: AtomicU64,
    stats: Stats,
}

impl Players {
    /// `now`: Unix seconds; nothing plays yet.
    pub fn new(now: u64) -> Players {
        Players {
            all: Mutex::default(),
            generation: AtomicU64::new(0),
            idle_since: AtomicU64::new(now),
            stats: Stats::default(),
        }
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Changes when outputs move between players.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Outputs moved between players: streams reopen on their player's outputs, cards kept
    /// open by another player are freed, and the outputs' live states start over.
    pub fn outputs_moved(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.evict_parked();
        self.each().iter().for_each(|p| p.status.lock().unwrap().outputs.clear());
    }

    /// A source starts playing: since when nothing played (0: something played already).
    pub fn playback_starting(&self) -> u64 {
        self.idle_since.swap(0, Ordering::Relaxed)
    }

    /// A player went idle: if none plays now, the silence starts `now`.
    pub fn playback_stopped(&self, now: u64) {
        if !self.busy() {
            self.idle_since.store(now, Ordering::Relaxed);
        }
    }

    pub fn get(&self, id: &str) -> Arc<Player> {
        self.all.lock().unwrap().entry(id.to_string()).or_insert_with(|| Arc::new(Player::new(id))).clone()
    }

    fn each(&self) -> Vec<Arc<Player>> {
        self.all.lock().unwrap().values().cloned().collect()
    }

    /// Stop this source wherever it plays.
    pub fn stop_source(&self, source: Source) {
        self.each().iter().for_each(|p| p.output.stop_source(source));
    }

    /// Something plays on a player.
    pub fn busy(&self) -> bool {
        self.each().iter().any(|p| p.output.current() != Source::Idle)
    }

    /// A player keeps outputs open.
    pub fn any_parked(&self) -> bool {
        self.each().iter().any(|p| p.parked())
    }

    /// Outputs moved between players: free every card kept open.
    pub fn evict_parked(&self) {
        self.each().iter().for_each(|p| p.evict_parked());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn players_play_on_their_own() {
        let players = Players::new(0);
        let (a, b) = (players.get("a"), players.get("b"));
        let (lease, _) = a.output.claim(Source::Network, None);
        let (_, previous) = b.output.claim(Source::Bluetooth, Some("phone".into()));
        assert!(previous.is_none());
        assert!(!lease.stopped());
        assert!(players.busy());
        players.stop_source(Source::Network);
        assert!(lease.stopped());
    }

    #[test]
    fn the_silence_starts_when_the_last_player_stops() {
        let players = Players::new(100);
        let player = players.get("a");
        let (lease, _) = player.output.claim(Source::Network, None);
        assert_eq!(players.playback_starting(), 100);
        players.playback_stopped(200);
        assert_eq!(players.playback_starting(), 0, "still playing: no silence");
        player.output.release(&lease); // the stream ended
        players.playback_stopped(300);
        assert_eq!(players.playback_starting(), 300);
    }

    #[test]
    fn a_player_is_kept_by_its_id() {
        let players = Players::new(0);
        assert!(Arc::ptr_eq(&players.get("g1"), &players.get("g1")));
    }
}

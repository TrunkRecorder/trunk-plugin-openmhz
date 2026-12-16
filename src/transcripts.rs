//! What was said in each call, as another plugin (Transcribe, Whisper) worked out, sent to a server
//! of one's own: `POST <server>/v1/ingest/transcript`. Trunk Server Pro takes it; a server that
//! doesn't have it answers 404, and isn't asked again until recording next starts. OpenMHz.com is
//! never sent one ([`crate::own_server`]).
//!
//! A transcript comes some seconds or minutes after its call, whose upload doesn't wait for it, and
//! goes once the call itself is up: whichever is first waits here for the other. Each server's go
//! from a thread of its own. What's waiting when recording stops is kept for next time.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use trunk_recorder_plugin::{CallRecord, Host, Transcript};

use crate::upload::{Told, Uploader};

/// Waits when the server has no such call: one just uploaded takes it a moment to file.
const NO_CALL_RETRY: [Duration; 4] = [Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(60), Duration::from_secs(300)];
/// Waits between tries when a server can't be reached: all of its transcripts wait.
const DOWN_RETRY: [Duration; 4] = [Duration::from_secs(10), Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(900)];
/// How long a call waits for its transcript, or a transcript for its call. (Only while recording.)
const HOLD: Duration = Duration::from_secs(2 * 3600);
/// Calls remembered, and transcripts waiting to go, at most: the oldest are dropped.
const MAX_CALLS: usize = 10_000;
const MAX_WAITING: usize = 5_000;

/// How sending a transcript went.
pub enum Answer {
    /// It doesn't have the call (yet).
    NoCall,
    /// Taken, not taken for good (and why), or worth another try.
    Told(Told, String),
}

/// Where a call went: what its transcript needs to find it there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Place {
    server: String,
    /// The system's name there. (Its key is looked up when sending: it's not written to disk.)
    name: String,
    talkgroup: u32,
    /// Unix seconds, as its upload said.
    start_time: i64,
}

/// A call, by its transmission id: where it went, and what was made of it.
#[derive(Default, Serialize, Deserialize)]
struct Call {
    at: u64,
    places: Vec<Place>,
    said: Vec<Transcript>,
}

/// A transcript on its way to one place.
#[derive(Clone, Serialize, Deserialize)]
struct Item {
    id: u64,
    to: Place,
    said: Transcript,
    due: u64,
    tries: usize,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    calls: HashMap<String, Call>,
    queue: Vec<Item>,
}

/// How a server is answering.
#[derive(Default)]
struct Lane {
    /// Its thread is sending one.
    busy: bool,
    /// Failed tries in a row, and when to try again.
    down: usize,
    not_before: u64,
    /// It doesn't take transcripts.
    off: bool,
    /// Systems whose key it refused (said once).
    refused: HashSet<String>,
}

#[derive(Default)]
struct State {
    kept: Saved,
    next_id: u64,
    lanes: HashMap<String, Lane>,
    closed: bool,
}

struct Shared {
    host: Host,
    state: Mutex<State>,
    wake: Condvar,
    /// The uploader and API key of each (server, system name).
    nodes: HashMap<(String, String), (Arc<Uploader>, String)>,
}

#[derive(Clone)]
pub struct Transcripts {
    shared: Arc<Shared>,
    file: PathBuf,
}

/// Unix ms.
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

/// The request's body.
fn body(to: &Place, t: &Transcript) -> Value {
    let mut said = json!({ "text": t.text });
    // (The server's limits on these.)
    for (name, value, most) in [("model", &t.model, 200), ("lang", &t.language, 16)] {
        if !value.is_empty() {
            said[name] = value.chars().take(most).collect::<String>().into();
        }
    }
    if !t.segments.is_empty() {
        let segment = |s: &trunk_recorder_plugin::Segment| {
            let mut v = json!({ "start": f64::from(s.start_ms) / 1000.0, "end": f64::from(s.end_ms) / 1000.0, "text": s.text });
            if let Some(c) = s.confidence {
                v["confidence"] = c.into();
            }
            v
        };
        said["segments"] = t.segments.iter().map(segment).collect();
    }
    json!({ "channel": { "ref": to.talkgroup }, "startedAt": to.start_time * 1000, "transcript": said })
}

impl State {
    fn send(&mut self, to: Place, said: Transcript) {
        if self.lanes.get(&to.server).is_some_and(|l| l.off) {
            return;
        }
        if self.kept.queue.len() >= MAX_WAITING {
            self.kept.queue.remove(0);
        }
        self.next_id += 1;
        self.kept.queue.push(Item { id: self.next_id, to, said, due: now(), tries: 0 });
    }

    /// The call `id`, remembered from now if it's new.
    fn call(&mut self, id: &str) -> &mut Call {
        let t = now();
        let calls = &mut self.kept.calls;
        if !calls.contains_key(id) && calls.len() >= MAX_CALLS {
            calls.retain(|_, c| c.at + ms(HOLD) > t);
            // Still full: the oldest tenth, so this isn't done for every call.
            if calls.len() >= MAX_CALLS {
                let mut ages: Vec<u64> = calls.values().map(|c| c.at).collect();
                ages.sort_unstable();
                let cut = ages[MAX_CALLS / 10];
                calls.retain(|_, c| c.at > cut);
            }
        }
        calls.entry(id.to_string()).or_insert_with(|| Call { at: t, ..Call::default() })
    }

    /// When `server`'s next one is due (the earliest), and which it is.
    fn next(&self, server: &str) -> Option<(u64, &Item)> {
        let not_before = self.lanes.get(server).map_or(0, |l| l.not_before);
        self.kept.queue.iter().filter(|i| i.to.server == server).map(|i| (i.due.max(not_before), i)).min_by_key(|(due, i)| (*due, i.id))
    }

    fn drop_item(&mut self, id: u64) {
        self.kept.queue.retain(|i| i.id != id);
    }
}

impl Transcripts {
    /// `nodes`: the server, system name, uploader and API key of each place that takes transcripts.
    pub fn start(host: Host, data_dir: &Path, nodes: Vec<(String, Arc<Uploader>, String)>) -> Transcripts {
        let nodes: HashMap<_, _> = nodes.into_iter().map(|(name, up, key)| ((up.server().to_string(), name), (up, key))).collect();
        let file = data_dir.join("transcripts.json");
        let mut kept: Saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let _ = std::fs::remove_file(&file);
        // Time stopped doesn't count. (A place since taken out of Setup has nowhere to go.)
        let t = now();
        kept.calls.values_mut().for_each(|c| c.at = t);
        kept.queue.retain(|i| nodes.contains_key(&(i.to.server.clone(), i.to.name.clone())));
        kept.queue.iter_mut().for_each(|i| i.due = i.due.min(t));
        let next_id = kept.queue.iter().map(|i| i.id).max().unwrap_or(0);
        let servers: HashSet<String> = nodes.keys().map(|(s, _)| s.clone()).collect();
        let lanes = servers.iter().map(|s| (s.clone(), Lane::default())).collect();
        let state = State { kept, next_id, lanes, closed: false };
        let shared = Arc::new(Shared { host, state: Mutex::new(state), wake: Condvar::new(), nodes });
        for server in servers {
            let shared = shared.clone();
            let _ = std::thread::Builder::new().name("transcripts".into()).spawn(move || run(&shared, &server));
        }
        Transcripts { shared, file }
    }

    /// `call` was uploaded to the system `name` on `server`: what's said in it goes there too.
    pub fn uploaded(&self, server: &str, name: &str, call: &CallRecord) {
        if call.transmission_id.is_empty() || !self.shared.nodes.contains_key(&(server.to_string(), name.to_string())) {
            return;
        }
        let place = Place { server: server.into(), name: name.into(), talkgroup: call.talkgroup, start_time: call.start_time };
        let mut g = self.shared.state.lock().unwrap();
        let c = g.call(&call.transmission_id);
        if c.places.contains(&place) {
            return;
        }
        c.places.push(place.clone());
        for said in c.said.clone() {
            g.send(place.clone(), said);
        }
        drop(g);
        self.shared.wake.notify_all();
    }

    /// What was said in the call `transmission_id`.
    pub fn said(&self, transmission_id: &str, t: Transcript) {
        if transmission_id.is_empty() || t.text.trim().is_empty() || self.shared.nodes.is_empty() {
            return;
        }
        let mut g = self.shared.state.lock().unwrap();
        let c = g.call(transmission_id);
        if c.said.contains(&t) {
            return;
        }
        c.said.push(t.clone());
        for place in c.places.clone() {
            g.send(place, t.clone());
        }
        drop(g);
        self.shared.wake.notify_all();
    }

    /// Send what's ready until `deadline`, and keep the rest for next time.
    pub fn shutdown(&self, deadline: Instant) {
        let mut g = self.shared.state.lock().unwrap();
        loop {
            let t = now();
            let working = g.lanes.iter().any(|(server, l)| l.busy || g.next(server).is_some_and(|(due, _)| due <= t));
            let left = deadline.saturating_duration_since(Instant::now());
            if !working || left.is_zero() {
                break;
            }
            g = self.shared.wake.wait_timeout(g, left).unwrap().0;
        }
        g.closed = true;
        self.shared.wake.notify_all();
        let t = now();
        g.kept.calls.retain(|_, c| c.at + ms(HOLD) > t);
        if g.kept.calls.is_empty() && g.kept.queue.is_empty() {
            return;
        }
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let saved = serde_json::to_vec(&g.kept).map_err(std::io::Error::from).and_then(|b| std::fs::write(&self.file, b));
        if let Err(e) = saved {
            self.shared.host.warn(format!("couldn't save {} waiting transcript(s): {e}", g.kept.queue.len()));
        }
    }
}

/// Sends `server`'s transcripts as they come due.
fn run(shared: &Shared, server: &str) {
    let host = &shared.host;
    let mut g = shared.state.lock().unwrap();
    while !g.closed {
        let t = now();
        let item = match g.next(server) {
            Some((due, i)) if due <= t => i.clone(),
            other => {
                let wait = other.map_or(Duration::from_secs(3600), |(due, _)| Duration::from_millis(due - t));
                g = shared.wake.wait_timeout(g, wait).unwrap().0;
                continue;
            }
        };
        let Some((uploader, key)) = shared.nodes.get(&(server.to_string(), item.to.name.clone())) else {
            g.drop_item(item.id);
            continue;
        };
        g.lanes.entry(server.to_string()).or_default().busy = true;
        drop(g);
        let answer = uploader.transcript(key, &body(&item.to, &item.said));
        g = shared.state.lock().unwrap();
        let State { lanes, kept, .. } = &mut *g;
        let lane = lanes.entry(server.to_string()).or_default();
        lane.busy = false;
        let (name, tg) = (&item.to.name, item.to.talkgroup);
        match answer {
            Answer::Told(Told::Later, why) => {
                if lane.down == 0 {
                    host.info(format!("transcripts for {server} wait: {why}"));
                }
                lane.not_before = now() + ms(DOWN_RETRY[lane.down.min(DOWN_RETRY.len() - 1)]);
                lane.down += 1;
            }
            answer => {
                lane.down = 0;
                match answer {
                    Answer::NoCall if item.tries < NO_CALL_RETRY.len() => {
                        if let Some(i) = kept.queue.iter_mut().find(|i| i.id == item.id) {
                            i.due = now() + ms(NO_CALL_RETRY[item.tries]);
                            i.tries += 1;
                        }
                    }
                    Answer::NoCall => {
                        host.info(format!("{server} has no call on {name}'s talkgroup {tg} for its transcript: not sent"));
                        g.drop_item(item.id);
                    }
                    Answer::Told(Told::NotThere, why) => {
                        host.info(format!("{server} doesn't take transcripts ({why}): none sent until recording starts again"));
                        lane.off = true;
                        kept.queue.retain(|i| i.to.server != server);
                    }
                    Answer::Told(Told::Refused, why) => {
                        if lane.refused.insert(name.clone()) {
                            host.warn(format!("{server} refused {name}'s transcripts: {why}"));
                        }
                        g.drop_item(item.id);
                    }
                    Answer::Told(Told::No, why) => {
                        host.warn(format!("{server} turned down the transcript of a call on {name}'s talkgroup {tg}: {why}"));
                        g.drop_item(item.id);
                    }
                    Answer::Told(..) => {
                        host.debug(format!("sent {server} the transcript of a call on {name}'s talkgroup {tg}"));
                        g.drop_item(item.id);
                    }
                }
            }
        }
        shared.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trunk_recorder_plugin::Segment;

    #[test]
    fn what_is_sent() {
        let to = Place { server: "s".into(), name: "n".into(), talkgroup: 101, start_time: 1_700_000_000 };
        let t = Transcript { text: "Engine 4.".into(), ..Default::default() };
        assert_eq!(body(&to, &t), json!({ "channel": { "ref": 101 }, "startedAt": 1_700_000_000_000i64, "transcript": { "text": "Engine 4." } }));
        let segments = vec![Segment { start_ms: 250, end_ms: 1500, text: "Engine 4.".into(), unit: Some(7), confidence: Some(0.5) }];
        let t = Transcript { language: "en".into(), model: "nova-3".into(), segments, ..t };
        assert_eq!(
            body(&to, &t)["transcript"],
            json!({ "text": "Engine 4.", "model": "nova-3", "lang": "en", "segments": [{ "start": 0.25, "end": 1.5, "text": "Engine 4.", "confidence": 0.5 }] })
        );
    }

    #[test]
    fn remembers_so_many_calls() {
        let mut s = State::default();
        for i in 0..MAX_CALLS + 5 {
            s.call(&i.to_string()).at = i as u64 + now();
        }
        assert!(s.kept.calls.len() <= MAX_CALLS);
        assert!(s.kept.calls.contains_key(&(MAX_CALLS + 4).to_string()) && !s.kept.calls.contains_key("0"));
    }
}

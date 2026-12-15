//! Node health reports to a server of one's own (`POST <server>/v1/ingest/health`): every 5
//! minutes, at a random point of each node's own, how well this recorder hears each system it
//! uploads. The report's format and timing are the recorder's (`docs/api/node-health.md`, and the
//! SDK's `health`); this adds where it goes and the key. OpenMHz.com is never sent one
//! ([`crate::own_server`]).
//!
//! Reports go from a thread of their own, so an upload never waits on one.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};
use trunk_recorder_plugin::health::{Answer, Failure, History, Recorder, Report, Reporter, Select};
use trunk_recorder_plugin::{Host, Totals};

/// What builds and sends the reports (the spec's `recorder.reporter`).
pub const REPORTER: &str = concat!("openmhz ", env!("CARGO_PKG_VERSION"));

/// One OpenMHz system: its name there and API key, and the part of the recorder it is.
#[derive(Debug, PartialEq)]
pub struct Node {
    pub name: String,
    pub api_key: String,
    pub select: Select,
}

/// A recorder system's nodes, one for each API key it uploads with. `own`: the system's name and
/// key (its sites without settings of their own go with it); `sites`: those with their own, and
/// that name and key.
pub fn nodes_of(short_name: &str, own: Option<(&str, &str)>, sites: &[(&str, (&str, &str))]) -> Vec<Node> {
    let mut others: BTreeMap<&str, (&str, Vec<&str>)> = BTreeMap::new();
    for &(site, (name, key)) in sites.iter().filter(|(_, (_, key))| own.is_none_or(|(_, k)| k != *key)) {
        others.entry(key).or_insert((name, Vec::new())).1.push(site);
    }
    let mut nodes = Vec::new();
    if let Some((name, key)) = own {
        let select = others.values().flat_map(|(_, s)| s).fold(Select::system(short_name), |select, site| select.except(site));
        nodes.push(Node { name: name.into(), api_key: key.into(), select });
    }
    for (key, (name, sites)) in others {
        let select = Select { only: Some(sites.iter().map(|s| s.to_string()).collect()), ..Select::system(short_name) };
        nodes.push(Node { name: name.into(), api_key: key.into(), select });
    }
    nodes
}

fn body(report: &Report) -> Vec<u8> {
    let mut v = serde_json::to_value(report).unwrap_or_default();
    if let Some(recorder) = v.get_mut("recorder").and_then(Value::as_object_mut) {
        recorder.insert("reporter".into(), REPORTER.into());
    }
    serde_json::to_vec(&v).unwrap_or_default()
}

/// Sends a report: the server's answer, or why it wasn't taken (and what to say about it).
fn send(agent: &ureq::Agent, url: &str, api_key: &str, report: &Report) -> Result<Answer, (Failure, String)> {
    let request = agent.post(url).header("Content-Type", "application/json").header("Authorization", format!("Bearer {api_key}"));
    let mut r = request.send(body(report).as_slice()).map_err(|e| (Failure::Unreachable, e.to_string()))?;
    let status = r.status().as_u16();
    let retry_after = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(str::to_string);
    let text = r.body_mut().read_to_string().unwrap_or_default();
    if let Some(f) = Failure::from_status(status, retry_after.as_deref()) {
        return Err((f, format!("HTTP {status}: {}", text.trim().chars().take(200).collect::<String>())));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => Ok(serde_json::from_value(v).unwrap_or_default()),
        // A page in the way, or a server that doesn't take reports.
        _ => Err((Failure::NotThere, "its answer isn't a health report's".into())),
    }
}

/// The reporting thread of one server: give it the recorder's totals as they come.
pub struct Reports {
    tx: Option<Sender<Totals>>,
    thread: Option<JoinHandle<()>>,
}

impl Reports {
    /// One report for each key: a key two recorder systems upload with is reported for the first.
    pub fn start(host: Host, server: &str, recorder: Recorder, nodes: Vec<Node>) -> Reports {
        let mut kept: Vec<Node> = Vec::new();
        for n in nodes {
            if !kept.iter().any(|k| k.api_key == n.api_key) {
                kept.push(n);
            }
        }
        let url = format!("{server}/v1/ingest/health");
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("health".into()).spawn(move || run(host, url, recorder, kept, rx)).ok();
        Reports { tx: Some(tx), thread }
    }

    pub fn push(&self, t: Totals) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(t);
        }
    }

    pub fn stop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(host: Host, url: String, recorder: Recorder, nodes: Vec<Node>, rx: Receiver<Totals>) {
    let agent = crate::upload::agent(Duration::from_secs(20));
    let mut nodes: Vec<(Node, Reporter, Option<String>)> = nodes
        .into_iter()
        .map(|n| {
            let r = Reporter::new(n.select.clone(), &n.api_key);
            (n, r, None)
        })
        .collect();
    let mut history = History::default();
    let (mut told_down, mut told_not_taken) = (false, false);
    while let Ok(now) = rx.recv() {
        history.push(now.clone());
        for (n, r, last_message) in nodes.iter_mut() {
            if !r.due(&now) {
                continue;
            }
            let Some(report) = r.report(&history, json!({ "shortName": n.name }), recorder.clone()) else { continue };
            // No time in it: the plugin was (re)started while recording. The next totals give it a window.
            if report.window.end <= report.window.start {
                continue;
            }
            match send(&agent, &url, &n.api_key, &report) {
                Ok(answer) => {
                    (told_down, told_not_taken) = (false, false);
                    r.delivered(&report, answer.next_s);
                    if let Some(m) = answer.message.filter(|m| !m.is_empty() && Some(m) != last_message.as_ref()) {
                        host.info(format!("the server on {}: {m}", n.name));
                        *last_message = Some(m);
                    }
                }
                Err((f, why)) => {
                    match f {
                        Failure::Refused => host.warn(format!("{url} refused {}'s health report ({why}): no more until recording starts again", n.name)),
                        Failure::Rejected => host.warn(format!("{url} turned down {}'s health report: {why}", n.name)),
                        // (Said once; the Reporter tries again less and less often, up to hourly.)
                        Failure::NotThere if !told_not_taken => {
                            told_not_taken = true;
                            host.info(format!("{url} doesn't take health reports ({why}); trying again less often"));
                        }
                        Failure::NotThere => {}
                        _ if !told_down => {
                            told_down = true;
                            host.debug(format!("{}'s health report not sent: {why}", n.name));
                        }
                        _ => {}
                    }
                    r.failed(&now, f);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_for_each_key() {
        let node = |name: &str, key: &str, select| Node { name: name.into(), api_key: key.into(), select };
        let only = |sites: &[&str]| Select { only: Some(sites.iter().map(|s| s.to_string()).collect()), ..Select::system("s") };
        assert_eq!(nodes_of("s", Some(("s", "k")), &[]), [node("s", "k", Select::system("s"))]);
        // A site given the system's own key is the system's; those sharing another are one node.
        let sites = [("north", ("s", "k")), ("south", ("south", "k2")), ("east", ("south", "k2"))];
        assert_eq!(
            nodes_of("s", Some(("s", "k")), &sites),
            [node("s", "k", Select::system("s").except("south").except("east")), node("south", "k2", only(&["south", "east"]))]
        );
        assert_eq!(nodes_of("s", None, &[("south", ("south", "k2"))]), [node("south", "k2", only(&["south"]))]);
    }
}

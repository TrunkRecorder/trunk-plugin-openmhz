//! OpenMHz — a Trunk Recorder Pro plugin that uploads recorded calls to
//! [OpenMHz](https://openmhz.com), as Trunk Recorder's OpenMHz uploader does.

mod health;
mod report;
mod transcripts;
mod upload;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use trunk_recorder_plugin::health::Recorder;
use trunk_recorder_plugin::{
    Attempt, CallQueue, ConcludedCall, Host, Manifest, Plugin, Product, ProductData, QueueOptions, Report, Setup, SiteScope, Status, System, SystemKind,
    TalkgroupFilter, Talkgroups, Topic, Totals, Transcript, format,
};

use report::Reporter;
use transcripts::Transcripts;
use upload::{Upload, Uploader};

pub const DEFAULT_SERVER: &str = "https://api.openmhz.com";

/// An address of OpenMHz.com, as a pattern the recorder's form reads (letters of either case): what
/// [`own_server`] says isn't the user's own. While the server matches it, the form shows what only
/// an own server takes (system details, health reports, transcripts) switched off, not to be set.
const OPENMHZ_COM: &str = r"^\s*([a-z][a-z0-9+.-]*://)?([^/?#]*@)?(api\.|www\.)?openmhz\.com\.?(:[^/?#]*)?([/?#].*)?$";

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
struct Config {
    /// Upload server
    ///
    /// Only for your own OpenMHz server
    #[schemars(url)]
    #[serde(alias = "uploadServer")]
    server: String,
    /// Shortest upload, s
    ///
    /// Shorter calls stay in your recordings · 0: every call with audio
    #[schemars(range(min = 0.0, max = 60.0))]
    min_upload_s: f64,
    /// Send system details
    ///
    /// The kind of system and its IDs
    #[schemars(extend("x-enabled-when" = {"server": {"not": {"pattern": OPENMHZ_COM}}}))]
    system_details: bool,
    /// Send health reports
    ///
    /// Every 5 minutes, how well each system is heard
    #[schemars(extend("x-enabled-when" = {"server": {"not": {"pattern": OPENMHZ_COM}}}))]
    health_reports: bool,
    /// Send transcripts
    ///
    /// What another plugin heard said in each call
    #[schemars(extend("x-enabled-when" = {"server": {"not": {"pattern": OPENMHZ_COM}}}))]
    transcripts: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { server: DEFAULT_SERVER.into(), min_upload_s: 0.0, system_details: true, health_reports: true, transcripts: true }
    }
}

#[derive(Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", default)]
struct SystemConfig {
    /// API key
    ///
    /// From the system's page on OpenMHz · empty: not uploaded
    #[schemars(extend("x-secret" = true, "x-required" = true))]
    api_key: String,
    /// Name on OpenMHz
    ///
    /// If not its short name here
    #[serde(alias = "openmhzSystemId")]
    system_name: String,
    // The talkgroups to upload: a menu, and the lists it asks for.
    #[serde(flatten)]
    talkgroups: Talkgroups,
}

/// Where a system's calls go.
struct Target {
    filter: TalkgroupFilter,
    /// The system, with its settings and its sites' ([`System::targets`]).
    system: System<Config, SystemConfig>,
}

/// The OpenMHz system settings send to: its name there (empty: `name`) and its API key (None: they have no key).
fn node<'a>(c: &'a SystemConfig, name: &'a str) -> Option<(&'a str, &'a str)> {
    let key = c.api_key.trim();
    let named = c.system_name.trim();
    (!key.is_empty()).then_some((if named.is_empty() { name } else { named }, key))
}

struct OpenMhz {
    queue: CallQueue,
    /// By system short name.
    targets: Arc<HashMap<String, Target>>,
    /// The copy's server.
    uploader: Arc<Uploader>,
    reporter: Reporter,
    transcripts: Transcripts,
    /// Health reports, a thread of their own (None: no system sends them).
    health: Option<health::Reports>,
}

/// Uploads worked on at once. Every system shares them: at 4800 calls an hour, the SDK's 2 would leave
/// each upload (its audio included) 1.5 s before calls start to wait.
const UPLOAD_THREADS: usize = 4;

/// The server's lane in the queue, and the name it goes by on the dashboard
/// ("OpenMHz at <host>"): OpenMHz's own is just "OpenMHz".
fn lane_of(server: &str) -> String {
    if server == DEFAULT_SERVER {
        return String::new();
    }
    server.split_once("://").map_or(server, |(_, r)| r).split('/').next().unwrap_or("").to_string()
}

impl Plugin for OpenMhz {
    type Config = Config;
    type SystemConfig = SystemConfig;

    fn manifest() -> Manifest {
        Manifest {
            name: "OpenMHz".into(),
            subscribe: vec![Topic::CallConcluded, Topic::Status, Topic::Totals, Topic::Product(Some(Transcript::KIND.into()))],
            audio_formats: vec![format::M4A.into()],
            homepage: "https://openmhz.com".into(),
            // A system can set its own shortest call, and whether its details, health and transcripts are sent.
            // The server is the copy's: a system that sends to another server is another copy of the plugin.
            // What only an own server takes is the copy's alone, as its server is: not a system's to set again.
            system_overrides: vec!["minUploadS".into()],
            // A site that's an OpenMHz system of its own.
            site_overrides: vec!["apiKey".into(), "systemName".into()],
            ..trunk_recorder_plugin::manifest!()
        }
    }

    fn start(host: Host, setup: Setup<Config, SystemConfig>) -> Result<Self, String> {
        // OpenMHz takes M4A or MP3, not WAV.
        if !setup.has_format(format::M4A) {
            return Err("No M4A encoder: install ffmpeg, then Start again".into());
        }
        // One server for the copy (a system that needs another is another copy).
        let server = setup.config.server.trim().trim_end_matches('/').to_string();
        if !(server.starts_with("https://") || server.starts_with("http://")) {
            return Err(format!("Upload server: a web address (https://…), not \"{server}\""));
        }
        let uploader = Arc::new(Uploader::new(&server));
        let lane = lane_of(&server);
        let to = if lane.is_empty() { String::new() } else { format!(" to {lane}") };
        // By short name, and the name of each system id: a call finds its system by id, the same
        // after a rename (one saved by a recorder before ids, by short name).
        let mut targets: HashMap<String, Target> = HashMap::new();
        let mut names: HashMap<u32, String> = HashMap::new();
        // The systems whose health is reported.
        let mut health_nodes: Vec<health::Node> = Vec::new();
        // The systems whose calls' transcripts are sent: the name there, the server and the key.
        let mut transcript_nodes: Vec<(String, Arc<Uploader>, String)> = Vec::new();
        let recorder = Recorder::of(&setup.host);
        let data_dir = setup.data_dir.clone();
        for s in setup.systems {
            let Some(c) = &s.config else { continue };
            let sites: Vec<(&str, (&str, &str))> = s.sites.iter().filter_map(|t| Some((t.name.as_str(), node(t.config.as_ref()?, &t.name)?))).collect();
            if node(c, &s.short_name).is_none() && sites.is_empty() {
                continue;
            }
            let filter = c.talkgroups.filter_for(&s.short_name)?;
            let filtered = if filter.is_empty() { String::new() } else { format!(", talkgroups: {}", filter.describe()) };
            match node(c, &s.short_name) {
                Some((name, key)) => host.info(format!("uploading {}{to} as {name} (key …{}){filtered}", s.short_name, last2(key))),
                None => host.info(format!("uploading {}{to} only from its sites with an OpenMHz system of their own{filtered}", s.short_name)),
            }
            for (site, (name, key)) in &sites {
                host.info(format!("uploading {}'s site {site} as {name} (key …{})", s.short_name, last2(key)));
            }
            if sends_health(&s.settings) {
                health_nodes.extend(health::nodes_of(&s.short_name, node(c, &s.short_name), &sites));
            }
            if sends_transcripts(&s.settings) {
                let all = node(c, &s.short_name).into_iter().chain(sites.iter().map(|(_, n)| *n));
                transcript_nodes.extend(all.map(|(name, key)| (name.to_string(), uploader.clone(), key.to_string())));
            }
            if s.id != 0 {
                names.insert(s.id, s.short_name.clone());
            }
            targets.insert(s.short_name.clone(), Target { filter, system: s });
        }
        if targets.is_empty() {
            return Err("No system has an API key: add one on its card in Setup".into());
        }
        let targets = Arc::new(targets);
        let mut reporter = Reporter::new(host.clone());
        // (Trunked systems are told of as their control channels are heard: `status`.)
        for t in targets.values().filter(|t| t.system.kind == SystemKind::Conventional && sends_details(&t.system.settings)) {
            if let Some((name, key)) = t.system.config.as_ref().and_then(|c| node(c, &t.system.short_name)) {
                reporter.tell(&uploader, name, key, report::Report::kind(t.system.kind));
            }
        }
        let health = (!health_nodes.is_empty()).then(|| health::Reports::start(host.clone(), &server, recorder.clone(), health_nodes));
        let transcripts = Transcripts::start(host.clone(), &data_dir, transcript_nodes);
        let said = transcripts.clone();
        let uploads = targets.clone();
        let sender = uploader.clone();
        let opts = QueueOptions { threads: UPLOAD_THREADS, noun: "upload", endpoint: Some("OpenMHz".into()), ..QueueOptions::saved_in(&data_dir) };
        let names = Arc::new(names);
        // A call's system: by its id, else (a call from before ids) its short name.
        let of = move |call: &ConcludedCall| names.get(&call.call.system_id).cloned().unwrap_or_else(|| call.call.short_name.clone());
        // A call's own details, which its reason leaves out.
        let log = host.clone();
        let queue = CallQueue::start_by(
            host,
            opts,
            move |_| lane.clone(),
            move |call: &ConcludedCall| {
                let Some(t) = uploads.get(&of(call)) else {
                    return Attempt::Skip("no API key for this system".into());
                };
                if !t.filter.passes(call.call.talkgroup) {
                    log.info(format!("{}: talkgroup {} isn't uploaded (talkgroup filter)", call.path, call.call.talkgroup));
                    return Attempt::Skip("talkgroup filter".into());
                }
                // An OpenMHz call is its audio: one with none (kept by "Keep calls with no audio"), or too little, stays local.
                if !call.call.has_audio() {
                    return Attempt::Skip("no audio".into());
                }
                let min_s = t.system.settings.min_upload_s;
                if (call.call.audio_ms() as f64) < min_s * 1000.0 {
                    return Attempt::Skip(format!("shorter than {min_s} s"));
                }
                let Some(m4a) = &call.files.m4a else {
                    return Attempt::Fail("no M4A for this call".into());
                };
                // Each OpenMHz system the sites that heard it send to, once (a site's named as the site unless given a name).
                let mut nodes: Vec<(&str, &str)> = Vec::new();
                for d in t.system.targets(&call.call) {
                    let name = d.site.map_or(t.system.short_name.as_str(), |s| s.name.as_str());
                    if let Some(n) = node(d.config, name).filter(|n| !nodes.contains(n)) {
                        nodes.push(n);
                    }
                }
                if nodes.is_empty() {
                    return Attempt::Skip("none of the sites that heard it has an OpenMHz system".into());
                }
                Attempt::together(nodes.into_iter().map(|(system, api_key)| {
                    let went = sender.upload(&Upload { system, api_key, call: &call.call, audio: m4a });
                    if matches!(went, Attempt::Done { .. }) && sends_transcripts(&t.system.settings) {
                        said.uploaded(sender.server(), system, &call.call);
                    }
                    went
                }))
            },
        );
        Ok(OpenMhz { queue, uploader, targets, reporter, transcripts, health })
    }

    fn call_concluded(&mut self, call: ConcludedCall) -> Report {
        self.queue.push(call)
    }

    fn product(&mut self, p: Product) {
        let (Some(call), ProductData::Transcript(t)) = (&p.call, p.data) else { return };
        let of = |t: &&Target| if call.system_id != 0 { t.system.id == call.system_id } else { t.system.short_name == call.short_name };
        if self.targets.values().find(of).is_some_and(|t| sends_transcripts(&t.system.settings)) {
            self.transcripts.said(&p.transmission_id, t);
        }
    }

    fn status(&mut self, status: Status) {
        for s in &status.systems {
            if let Some((name, key)) = site_node(&self.targets, &s.scope) {
                self.reporter.tell(&self.uploader, name, key, report::Report::of(&s.scope));
            }
        }
    }

    fn totals(&mut self, t: Totals) {
        if let Some(h) = &self.health {
            h.push(t.clone());
        }
    }

    fn shutdown(&mut self, grace: Duration) {
        let deadline = Instant::now() + grace.mul_f64(0.9);
        self.queue.shutdown(grace);
        self.transcripts.shutdown(deadline);
        if let Some(h) = &mut self.health {
            h.stop();
        }
    }
}

/// Whether `server` is one of the user's own, not OpenMHz.com (however its address is written).
/// OpenMHz.com runs the original trunk-server, which takes calls and nothing else: it's sent no
/// system details, health reports or transcripts.
fn own_server(server: &str) -> bool {
    let server = server.trim().to_ascii_lowercase();
    let address = server.split_once("://").map_or(server.as_str(), |(_, rest)| rest);
    let host = address.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default().split(':').next().unwrap_or_default().trim_end_matches('.');
    !matches!(host, "api.openmhz.com" | "openmhz.com" | "www.openmhz.com")
}

fn sends_details(c: &Config) -> bool {
    c.system_details && own_server(&c.server)
}

fn sends_health(c: &Config) -> bool {
    c.health_reports && own_server(&c.server)
}

fn sends_transcripts(c: &Config) -> bool {
    c.transcripts && own_server(&c.server)
}

/// The OpenMHz system a site's calls go to: its own, else its system's.
fn site_node<'a>(targets: &'a HashMap<String, Target>, scope: &SiteScope) -> Option<(&'a str, &'a str)> {
    let t = targets.values().find(|t| if scope.system_id != 0 { t.system.id == scope.system_id } else { t.system.short_name == scope.short_name })?;
    if !sends_details(&t.system.settings) {
        return None;
    }
    let own = t.system.sites.iter().find(|s| if scope.site_id != 0 { s.id == scope.site_id } else { s.name == scope.site_name });
    let (name, key) = match own.and_then(|s| Some((s, s.config.as_ref()?))) {
        Some((site, c)) => node(c, &site.name)?,
        None => node(t.system.config.as_ref()?, &t.system.short_name)?,
    };
    Some((name, key))
}

/// The key's last two characters, to tell keys apart in the log.
fn last2(key: &str) -> String {
    let k: Vec<char> = key.trim().chars().collect();
    k[k.len().saturating_sub(2)..].iter().collect()
}

fn main() {
    trunk_recorder_plugin::run::<OpenMhz>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use trunk_recorder_plugin::testing::{self, MockServer};
    use trunk_recorder_plugin::{CallCopy, EXIT_CONFIG, HostMessage, Outcome, SiteIdentity, SiteInfo, State, SystemInfo, SystemStatus, Total};

    /// OpenMHz as its upload handler answers: key "good" is right for "sys1".
    fn openmhz() -> MockServer {
        MockServer::start(|req| {
            let key = String::from_utf8(req.form_field("api_key").unwrap_or_default()).unwrap();
            match (req.path.as_str(), key.as_str()) {
                ("/sys1/upload", "good") => (200, String::new()),
                ("/sys1/upload", _) => (500, "API Keys do not match!\n".into()),
                (_, _) => (500, "ShortName does not exist: x\n".into()),
            }
        })
    }

    /// A site with an OpenMHz system of its own (its settings in Setup): the calls it heard go there
    /// (named as the site unless given a name), whichever copy was kept; those only the others heard, to the system's.
    #[test]
    fn a_site_of_its_own() {
        let (dir, server) = (testing::temp_dir("omhz"), openmhz());
        // (The recorder sends each site's settings as the system's with what it sets again.)
        let mut h = testing::hello(&dir, json!({ "server": server.url() }));
        h.systems[0].config = json!({ "apiKey": "good" });
        h.systems[0].sites = vec![
            SiteInfo { id: 7, name: "north".into(), config: Value::Null },
            SiteInfo { id: 8, name: "south".into(), config: json!({ "apiKey": "southkey" }) },
            SiteInfo { id: 9, name: "east".into(), config: json!({ "apiKey": "eastkey", "systemName": "east-omhz" }) },
        ];
        let call = |tg, heard: &[(u32, &str)]| {
            let mut c = testing::call(&dir, "sys1", tg);
            c.call.site = heard[0].1.into();
            c.call.copies = heard.iter().map(|&(site_id, site)| CallCopy { site_id, site: site.into(), ..Default::default() }).collect();
            HostMessage::CallConcluded(c)
        };
        testing::run::<OpenMhz>([HostMessage::Hello(h), call(101, &[(7, "north")]), call(102, &[(7, "north"), (8, "south")]), call(103, &[(9, "east")])]);
        let mut sent: Vec<(String, String)> =
            server.requests().iter().map(|r| (r.path.clone(), String::from_utf8(r.form_field("api_key").unwrap_or_default()).unwrap())).collect();
        sent.sort();
        assert_eq!(
            sent,
            [
                ("/east-omhz/upload".into(), "eastkey".into()),
                ("/south/upload".into(), "southkey".into()),
                ("/sys1/upload".into(), "good".into()),
                ("/sys1/upload".into(), "good".into())
            ],
            "north's: the system's; north and south's: both; east's: its own, by its name there"
        );
    }

    /// What was told about systems: (key, body), once `n` have come (they're sent from other threads).
    fn told(server: &MockServer, n: usize) -> Vec<(String, Value)> {
        let of = |s: &MockServer| -> Vec<(String, Value)> {
            let reports = s.requests().into_iter().filter(|r| r.path == "/v1/ingest/system");
            reports.map(|r| (r.header("authorization").unwrap_or_default().to_string(), serde_json::from_slice(&r.body).unwrap())).collect()
        };
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while of(server).len() < n && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(50));
        let mut all = of(server);
        all.sort_by_key(|(k, v)| (k.clone(), v.to_string().len()));
        all
    }

    fn status(sites: &[(u32, &str, SiteIdentity)]) -> HostMessage {
        let systems = sites.iter().map(|&(site_id, site, identity)| SystemStatus {
            scope: SiteScope { short_name: "sys1".into(), site_id, site_name: site.into(), identity, ..Default::default() },
            ..Default::default()
        });
        HostMessage::Status(Status { systems: systems.collect(), ..Default::default() })
    }

    /// Each system is told what it is as its control channel says so: the kind, then the identity, once each.
    #[test]
    fn tells_the_server_what_a_system_is() {
        let (dir, server) = (testing::temp_dir("openmhz-told"), MockServer::start(|_| (200, "{}".into())));
        let id = SiteIdentity { wacn: Some(0xBEE00), sys_id: Some(0x3AB), ..Default::default() };
        let (unheard, heard) = (status(&[(0, "sys1", SiteIdentity::default())]), status(&[(0, "sys1", id)]));
        testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "good" })), unheard.clone(), unheard.clone(), heard.clone(), heard, unheard]);
        let key = "Bearer good".to_string();
        assert_eq!(told(&server, 2), [(key.clone(), json!({ "kind": "p25" })), (key, json!({ "kind": "p25", "wacn": 0xBEE00, "sysid": 0x3AB }))]);
    }

    #[test]
    fn tells_of_a_site_with_a_key_of_its_own() {
        let (dir, server) = (testing::temp_dir("openmhz-told-site"), MockServer::start(|_| (200, "{}".into())));
        let mut h = testing::hello(&dir, json!({ "server": server.url() }));
        h.systems[0].config = json!({ "apiKey": "main" });
        h.systems[0].sites = vec![
            SiteInfo { id: 7, name: "north".into(), config: Value::Null },
            SiteInfo { id: 8, name: "south".into(), config: json!({ "apiKey": "southkey" }) },
        ];
        let id = SiteIdentity { wacn: Some(1), sys_id: Some(2), ..Default::default() };
        testing::run::<OpenMhz>([HostMessage::Hello(h), status(&[(7, "north", id), (8, "south", id)])]);
        let keys: Vec<String> = told(&server, 2).into_iter().map(|t| t.0).collect();
        assert_eq!(keys, ["Bearer main", "Bearer southkey"]);
    }

    /// OpenMHz.com is never told (however its address is typed), nor a server it's turned off for.
    #[test]
    fn system_details_are_optional() {
        let config = |v: Value| serde_json::from_value::<Config>(v).unwrap();
        assert!(!sends_details(&Config::default()));
        assert!(!sends_details(&config(json!({ "server": " https://api.openmhz.com/ ", "systemDetails": true }))));
        assert!(sends_details(&config(json!({ "server": "http://localhost:3000" }))));

        let (dir, server) = (testing::temp_dir("openmhz-told-off"), openmhz());
        let mut h = testing::hello(&dir, json!({ "server": server.url(), "systemDetails": false }));
        h.systems[0].config = json!({ "apiKey": "good" });
        let id = SiteIdentity { wacn: Some(1), sys_id: Some(2), ..Default::default() };
        let out = testing::run::<OpenMhz>([HostMessage::Hello(h), status(&[(0, "sys1", id)]), HostMessage::CallConcluded(testing::call(&dir, "sys1", 101))]);
        assert_eq!(out.results()[0].1, Outcome::Ok);
        assert!(told(&server, 0).is_empty());
    }

    #[test]
    fn openmhz_com_however_its_written() {
        // (As the form reads it: letters of either case.)
        let openmhz_com = regex::RegexBuilder::new(OPENMHZ_COM).case_insensitive(true).build().unwrap();
        for s in [
            DEFAULT_SERVER,
            "http://api.openmhz.com",
            "https://API.OpenMHz.com/",
            " https://api.openmhz.com:443/x",
            "https://openmhz.com",
            "https://www.openmhz.com.",
            "https://u:p@api.openmhz.com",
        ] {
            assert!(!own_server(s), "{s}");
            assert!(openmhz_com.is_match(s), "the form's pattern: {s}");
            let c = Config { server: s.into(), ..Default::default() };
            assert!(!sends_details(&c) && !sends_health(&c) && !sends_transcripts(&c), "{s}");
        }
        for s in ["http://localhost:3000", "https://radio.example/openmhz.com", "https://notopenmhz.com", "https://api.openmhz.com.example"] {
            assert!(own_server(s), "{s}");
            assert!(!openmhz_com.is_match(s), "the form's pattern: {s}");
        }
    }

    /// `minutes` of the recorder's totals, as it sends them every 10 s: two sites of sys1.
    fn totals(minutes: u32) -> Vec<HostMessage> {
        let one = |time: f64| {
            let up = time - 1000.0;
            let count = |n: f64| Total { sum: n, s: up, now: None };
            let mut t = Totals { time, since: 1000.0, ..Default::default() };
            for (id, site) in [(7, "north"), (8, "south")] {
                let key = format!("sys/sys1/site/{site}");
                t.series.extend([
                    (format!("{key}/cc/good"), count(up * 40.0)),
                    (format!("{key}/cc/locked"), Total { sum: up, s: up, now: Some(1.0) }),
                    (format!("{key}/calls/started"), count(up)),
                    (format!("{key}/calls/recorded"), count(up)),
                ]);
                t.sites.push(SiteScope { short_name: "sys1".into(), site_id: id, site_name: site.into(), key, ..Default::default() });
            }
            HostMessage::Totals(t)
        };
        (0..=minutes * 6).map(|i| one(1000.0 + f64::from(i) * 10.0)).collect()
    }

    /// Health reports sent: (key, report).
    fn health(server: &MockServer) -> Vec<(String, Value)> {
        let reports = server.requests().into_iter().filter(|r| r.path == "/v1/ingest/health");
        reports.map(|r| (r.header("authorization").unwrap_or_default().to_string(), serde_json::from_slice(&r.body).unwrap())).collect()
    }

    fn health_run(answer: (u16, &'static str), settings: Value) -> (MockServer, testing::Output) {
        let server = MockServer::start(move |_| (answer.0, answer.1.into()));
        let mut config = json!({ "server": server.url() });
        config.as_object_mut().unwrap().extend(settings.as_object().unwrap().clone());
        let mut h = testing::hello(&testing::temp_dir("openmhz-health"), config);
        h.systems[0].config = json!({ "apiKey": "main" });
        h.systems[0].sites = vec![
            SiteInfo { id: 7, name: "north".into(), config: Value::Null },
            SiteInfo { id: 8, name: "south".into(), config: json!({ "apiKey": "southkey" }) },
        ];
        let out = testing::run::<OpenMhz>(std::iter::once(HostMessage::Hello(h)).chain(totals(13)));
        (server, out)
    }

    #[test]
    fn health_reports_go_to_each_key() {
        let (server, _) = health_run((200, "{}"), json!({}));
        let sent = health(&server);
        let of = |key: &str| sent.iter().filter(|(k, _)| k == key).map(|(_, r)| r.clone()).collect::<Vec<_>>();
        let (main, south) = (of("Bearer main"), of("Bearer southkey"));
        assert!(main.len() >= 2 && south.len() >= 2, "{} {}", main.len(), south.len());
        assert_eq!(main[0]["node"], json!({ "shortName": "sys1" }), "no key in the report itself");
        assert_eq!(main[0]["recorder"]["reporter"], health::REPORTER);
        let sites = |r: &Value| r["sites"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!((sites(&main[0]), sites(&south[0])), (vec!["north".to_string()], vec!["south".to_string()]));
        assert_eq!(main[0]["window"]["end"], main[1]["window"]["start"]);
        assert_eq!(main[0]["sites"][0]["cc"]["lockedS"], main[0]["window"]["end"].as_f64().unwrap() - 1000.0);
    }

    #[test]
    fn health_reports_can_be_turned_off() {
        assert!(health(&health_run((200, "{}"), json!({ "healthReports": false })).0).is_empty());
    }

    /// The original trunk-server has no such address: said once, and asked less and less often.
    #[test]
    fn a_server_that_takes_no_health_reports() {
        let (server, out) = health_run((404, "Cannot POST /v1/ingest/health"), json!({}));
        assert!(health(&server).len() <= 4, "{}", health(&server).len());
        assert_eq!(out.logs().iter().filter(|l| l.1.contains("doesn't take health reports")).count(), 1, "{:?}", out.logs());
        assert!(!matches!(out.status(), Some((State::Error | State::Warning, _))), "{:?}", out.status());
    }

    /// A server without it (the original trunk-server) is asked once, and calls upload as ever.
    #[test]
    fn a_server_that_takes_no_reports() {
        let server = MockServer::start(|req| if req.path == "/v1/ingest/system" { (404, String::new()) } else { (200, String::new()) });
        let dir = testing::temp_dir("openmhz-told-404");
        let s = status(&[(0, "sys1", SiteIdentity::default())]);
        let out = testing::run::<OpenMhz>([
            hello(&dir, server.url(), json!({ "apiKey": "good" })),
            s.clone(),
            s,
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 101)),
        ]);
        assert_eq!(out.results()[0].1, Outcome::Ok);
        assert_eq!(told(&server, 1).len(), 1);
    }

    fn hello(dir: &std::path::Path, server: &str, system: Value) -> HostMessage {
        let mut h = testing::hello(dir, json!({ "server": server }));
        h.systems[0].config = system;
        HostMessage::Hello(h)
    }

    /// Call `tg` of sys1, by its transmission id.
    fn heard(dir: &std::path::Path, tg: u32) -> HostMessage {
        let mut c = testing::call(dir, "sys1", tg);
        c.call.transmission_id = format!("sys1-{tg}");
        HostMessage::CallConcluded(c)
    }

    /// What another plugin made of call `tg`, as the recorder sends it on.
    fn said(tg: u32, text: &str) -> HostMessage {
        let call = trunk_recorder_plugin::ProductCall { short_name: "sys1".into(), talkgroup: tg, ..Default::default() };
        let t = Transcript { text: text.into(), model: "nova-3".into(), ..Default::default() };
        HostMessage::Product(Product { by: "transcribe".into(), call: Some(call), ..Product::of(format!("sys1-{tg}"), t) })
    }

    /// Transcripts sent: (key, talkgroup, text).
    fn transcripts(server: &MockServer) -> Vec<(String, u64, String)> {
        let sent = server.requests().into_iter().filter(|r| r.path == "/v1/ingest/transcript").map(|r| {
            let v: Value = serde_json::from_slice(&r.body).unwrap();
            let key = r.header("authorization").unwrap_or_default().replace("Bearer ", "");
            (key, v["channel"]["ref"].as_u64().unwrap(), v["transcript"]["text"].as_str().unwrap().to_string())
        });
        let mut sent: Vec<_> = sent.collect();
        sent.sort();
        sent
    }

    /// Whichever is first waits for the other, and a call that isn't uploaded keeps its transcript here.
    #[test]
    fn a_transcript_goes_once_its_call_is_up() {
        let (dir, server) = (testing::temp_dir("openmhz-said"), MockServer::start(|_| (200, "{}".into())));
        let system = json!({ "apiKey": "good", "talkgroupMode": "allBut", "talkgroupDeny": ["103"] });
        let messages = [
            heard(&dir, 101),
            said(101, "After."),
            said(102, "Before."),
            heard(&dir, 102),
            heard(&dir, 103),
            said(103, "Filtered."),
            said(101, "After."),
            said(104, " "),
        ];
        testing::run::<OpenMhz>(std::iter::once(hello(&dir, server.url(), system)).chain(messages));
        assert_eq!(transcripts(&server), [("good".into(), 101, "After.".into()), ("good".into(), 102, "Before.".into())]);
        let first = server.requests().iter().position(|r| r.path == "/v1/ingest/transcript").unwrap();
        assert!(server.requests()[..first].iter().any(|r| r.path == "/sys1/upload"));
        let start = testing::call(&dir, "sys1", 102).call.start_time;
        let sent: Vec<Value> =
            server.requests().iter().filter(|r| r.path == "/v1/ingest/transcript").map(|r| serde_json::from_slice(&r.body).unwrap()).collect();
        assert!(sent.iter().any(|v| v["startedAt"] == start * 1000), "the start its upload gave: {sent:?}");
    }

    #[test]
    fn a_transcript_goes_wherever_its_call_did() {
        let (dir, server) = (testing::temp_dir("openmhz-said-sites"), MockServer::start(|_| (200, "{}".into())));
        let mut h = testing::hello(&dir, json!({ "server": server.url() }));
        h.systems[0].config = json!({ "apiKey": "main" });
        h.systems[0].sites = vec![
            SiteInfo { id: 7, name: "north".into(), config: Value::Null },
            SiteInfo { id: 8, name: "south".into(), config: json!({ "apiKey": "southkey" }) },
        ];
        let mut c = testing::call(&dir, "sys1", 101);
        c.call.transmission_id = "sys1-101".into();
        c.call.copies = [(7, "north"), (8, "south")].map(|(site_id, site)| CallCopy { site_id, site: site.into(), ..Default::default() }).into();
        testing::run::<OpenMhz>([HostMessage::Hello(h), HostMessage::CallConcluded(c), said(101, "Hi.")]);
        assert_eq!(transcripts(&server), [("main".into(), 101, "Hi.".into()), ("southkey".into(), 101, "Hi.".into())]);
    }

    /// A server still filing the call is asked again; what's left when recording stops goes next time.
    #[test]
    fn a_transcript_waits_for_its_call_and_for_the_server() {
        use std::sync::atomic::{AtomicU16, Ordering};
        let dir = testing::temp_dir("openmhz-said-later");
        let answer = Arc::new(AtomicU16::new(404));
        let a = answer.clone();
        let server = MockServer::start(move |req| match (req.path.as_str(), a.load(Ordering::SeqCst)) {
            ("/v1/ingest/transcript", 404) => (404, json!({ "error": { "code": "call_not_found", "message": "x" } }).to_string()),
            ("/v1/ingest/transcript", status) => (status, "{}".into()),
            _ => (200, "{}".into()),
        });
        let start = || hello(&dir, server.url(), json!({ "apiKey": "good" }));
        testing::run::<OpenMhz>([start(), heard(&dir, 101), said(101, "Later."), heard(&dir, 102)]);
        assert_eq!(transcripts(&server).len(), 1);
        answer.store(503, Ordering::SeqCst);
        testing::run::<OpenMhz>([start()]);
        assert_eq!(transcripts(&server).len(), 2);
        // Call 102 went up two runs ago: its transcript still finds it.
        answer.store(200, Ordering::SeqCst);
        testing::run::<OpenMhz>([start(), said(102, "Much later.")]);
        assert_eq!(transcripts(&server)[2..], [("good".into(), 101, "Later.".into()), ("good".into(), 102, "Much later.".into())]);
        testing::run::<OpenMhz>([start()]);
        assert_eq!(transcripts(&server).len(), 4, "each taken once");
        let kept = std::fs::read_to_string(dir.join("data/transcripts.json")).unwrap();
        assert!(!kept.contains("good"), "no API key on disk: {kept}");
    }

    /// The original trunk-server has no such address: asked once, and calls upload as ever.
    #[test]
    fn a_server_that_takes_no_transcripts() {
        let (dir, server) = (testing::temp_dir("openmhz-said-404"), openmhz_without_more());
        let out = testing::run::<OpenMhz>([
            hello(&dir, server.url(), json!({ "apiKey": "good" })),
            heard(&dir, 101),
            heard(&dir, 102),
            said(101, "a"),
            said(102, "b"),
        ]);
        assert!(out.results().iter().all(|r| r.1 == Outcome::Ok));
        assert_eq!(transcripts(&server).len(), 1);
        assert_eq!(out.logs().iter().filter(|l| l.1.contains("doesn't take transcripts")).count(), 1, "{:?}", out.logs());
    }

    fn openmhz_without_more() -> MockServer {
        MockServer::start(|req| if req.path.starts_with("/v1/") { (404, "Cannot POST".into()) } else { (200, String::new()) })
    }

    #[test]
    fn transcripts_can_be_turned_off() {
        let (dir, server) = (testing::temp_dir("openmhz-said-off"), MockServer::start(|_| (200, "{}".into())));
        let mut h = testing::hello(&dir, json!({ "server": server.url(), "transcripts": false }));
        h.systems[0].config = json!({ "apiKey": "good" });
        testing::run::<OpenMhz>([HostMessage::Hello(h), heard(&dir, 101), said(101, "Hi.")]);
        assert!(transcripts(&server).is_empty());
        assert!(!dir.join("data/transcripts.json").exists());
    }

    #[test]
    fn a_call_with_no_audio_is_skipped_not_uploaded() {
        let (dir, server) = (testing::temp_dir("openmhz-silent"), openmhz());
        let mut call = testing::call(&dir, "sys1", 101);
        (call.call.call_length, call.call.call_length_ms) = (0.0, 0);
        let out = testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "good" })), HostMessage::CallConcluded(call)]);
        let r = out.results();
        assert_eq!(r[0].1, Outcome::Skipped, "{r:?}");
        assert!(r[0].2.contains("no audio"), "{}", r[0].2);
        assert!(server.requests().is_empty());
    }

    /// The recorder's `call_length` is whole seconds: a 0.4 s call says 0 there, and has audio.
    fn call_of(dir: &std::path::Path, tg: u32, ms: i64) -> HostMessage {
        let mut c = testing::call(dir, "sys1", tg);
        (c.call.call_length, c.call.call_length_ms) = ((ms as f64 / 1000.0).round(), ms);
        HostMessage::CallConcluded(c)
    }

    #[test]
    fn by_default_any_call_with_audio_is_uploaded() {
        let (dir, server) = (testing::temp_dir("openmhz-short"), openmhz());
        let out = testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "good" })), call_of(&dir, 101, 400)]);
        assert_eq!(out.results()[0].1, Outcome::Ok);
    }

    #[test]
    fn min_upload_s_keeps_short_calls_local() {
        let (dir, server) = (testing::temp_dir("openmhz-min"), openmhz());
        let mut h = testing::hello(&dir, json!({ "server": server.url(), "minUploadS": 1.0 }));
        h.systems[0].config = json!({ "apiKey": "good" });
        let calls = [(101, 400), (102, 990), (103, 1000), (104, 5000)].map(|(tg, ms)| call_of(&dir, tg, ms));
        let out = testing::run::<OpenMhz>(std::iter::once(HostMessage::Hello(h)).chain(calls));
        // (Uploads run at once: results come as they finish.)
        let mut results = out.results();
        results.sort_by(|a, b| a.0.cmp(&b.0));
        let outcomes: Vec<Outcome> = results.into_iter().map(|r| r.1).collect();
        assert_eq!(outcomes, [Outcome::Skipped, Outcome::Skipped, Outcome::Ok, Outcome::Ok]);
        assert_eq!(server.requests().len(), 2);
    }

    #[test]
    fn a_patched_call_sends_its_patch_list() {
        let (dir, server) = (testing::temp_dir("openmhz-patch"), openmhz());
        let mut call = testing::call(&dir, "sys1", 65001);
        call.call.patched_talkgroups = vec![101, 202, 65001];
        let out = testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "good" })), HostMessage::CallConcluded(call)]);
        assert!(out.ready(), "{:?}", out.messages);
        let r = &server.requests()[0];
        assert_eq!(String::from_utf8(r.form_field("patch_list").unwrap()).unwrap(), "[101,202,65001]");
    }

    #[test]
    fn uploads_a_call_as_trunk_recorder_does() {
        let (dir, server) = (testing::temp_dir("openmhz"), openmhz());
        let call = testing::call(&dir, "sys1", 101);
        let out = testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "good" })), HostMessage::CallConcluded(call.clone())]);
        assert!(out.ready(), "{:?}", out.messages);
        assert_eq!(out.results(), vec![(call.path.clone(), Outcome::Ok, String::new(), String::new())]);
        let r = &server.requests()[0];
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/sys1/upload"));
        let field = |n: &str| String::from_utf8(r.form_field(n).unwrap()).unwrap();
        assert_eq!(field("talkgroup_num"), "101");
        assert_eq!(field("freq"), "851012500");
        assert_eq!(field("start_time"), call.call.start_time.to_string());
        assert_eq!(field("stop_time"), call.call.stop_time.to_string());
        assert_eq!(field("call_length"), "3");
        assert_eq!(field("error_count"), "2");
        assert_eq!(field("emergency"), "0");
        assert_eq!(field("patch_list"), "[]");
        let sources: Value = serde_json::from_str(&field("source_list")).unwrap();
        assert_eq!(sources, json!([{ "pos": 0.0, "src": 1234, "tag": "" }]));
        // The M4A, by a name OpenMHz accepts.
        assert!(r.form_file_name("call").unwrap().ends_with(".m4a"));
        assert_eq!(r.form_field("call").unwrap(), std::fs::read(call.files.m4a.unwrap()).unwrap());
    }

    #[test]
    fn a_wrong_key_fails_without_retrying() {
        let (dir, server) = (testing::temp_dir("openmhz"), openmhz());
        let call = testing::call(&dir, "sys1", 101);
        let out = testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "bad" })), HostMessage::CallConcluded(call)]);
        let r = out.results();
        assert_eq!(r[0].1, Outcome::Failed);
        assert!(r[0].2.contains("API key"), "{}", r[0].2);
        assert_eq!(server.requests().len(), 1);
    }

    /// A call saved in an earlier run carries that run's system number; it
    /// is still uploaded with its own system's key, found by short name.
    #[test]
    fn a_call_from_an_earlier_run_finds_its_system_by_name() {
        let (dir, server) = (testing::temp_dir("openmhz"), openmhz());
        let mut call = testing::call(&dir, "sys1", 5);
        call.system = 7;
        let out = testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "good" })), HostMessage::CallConcluded(call)]);
        assert_eq!(out.results()[0].1, Outcome::Ok);
        assert_eq!(server.requests()[0].path, "/sys1/upload");
    }

    #[test]
    fn a_system_by_another_name() {
        let (dir, server) = (testing::temp_dir("openmhz"), openmhz());
        let out = testing::run::<OpenMhz>([
            hello(&dir, server.url(), json!({ "apiKey": "good", "systemName": "elsewhere" })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 5)),
        ]);
        assert_eq!(server.requests()[0].path, "/elsewhere/upload");
        assert!(out.results()[0].2.contains("no system named elsewhere"));
    }

    #[test]
    fn trunk_recorders_setting_name_still_works() {
        let (dir, server) = (testing::temp_dir("openmhz"), openmhz());
        testing::run::<OpenMhz>([
            hello(&dir, server.url(), json!({ "apiKey": "good", "openmhzSystemId": "old" })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 5)),
        ]);
        assert_eq!(server.requests()[0].path, "/old/upload");
    }

    #[test]
    fn a_server_that_is_down_keeps_the_call_for_next_time() {
        let dir = testing::temp_dir("openmhz");
        // Nothing listens on port 9 (discard) on a test machine.
        let out = testing::run::<OpenMhz>([
            hello(&dir, "http://127.0.0.1:9", json!({ "apiKey": "good" })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 5)),
        ]);
        assert!(out.results().is_empty(), "{:?}", out.results());
        assert!(matches!(out.status(), Some((State::Warning, _))));
        let saved = std::fs::read_to_string(dir.join("data/queue.jsonl")).unwrap();
        assert_eq!(saved.lines().count(), 1);
    }

    #[test]
    fn trunk_recorders_server_setting_name_works() {
        let (dir, server) = (testing::temp_dir("openmhz"), openmhz());
        let mut h = testing::hello(&dir, json!({ "uploadServer": server.url() }));
        h.systems[0].config = json!({ "apiKey": "good" });
        testing::run::<OpenMhz>([HostMessage::Hello(h), HostMessage::CallConcluded(testing::call(&dir, "sys1", 5))]);
        assert_eq!(server.requests().len(), 1);
    }

    /// Only some talkgroups, or all but some: the others are skipped, and an entry that isn't a talkgroup stops it starting.
    #[test]
    fn talkgroups() {
        let (dir, server) = (testing::temp_dir("openmhz"), openmhz());
        let out = testing::run::<OpenMhz>([
            hello(&dir, server.url(), json!({ "apiKey": "good", "talkgroupMode": "only", "talkgroupAllow": ["100-199", "5*"], "talkgroupDeny": [150] })),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 101)),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 150)),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 512)),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 300)),
        ]);
        let mut sent: Vec<String> = server.requests().iter().map(|r| String::from_utf8(r.form_field("talkgroup_num").unwrap()).unwrap()).collect();
        sent.sort();
        assert_eq!(sent, ["101", "512"]);
        let skipped: Vec<_> = out.results().into_iter().filter(|r| r.1 == Outcome::Skipped).collect();
        assert_eq!(skipped.len(), 2, "{skipped:?}");
        // One reason for every filtered call; which talkgroup is in the log.
        assert!(skipped.iter().all(|r| r.2 == "talkgroup filter"), "{skipped:?}");
        assert!(out.logs().iter().any(|(_, l)| l.ends_with("talkgroup 150 isn't uploaded (talkgroup filter)")), "{:?}", out.logs());
        let out = testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "good", "talkgroupMode": "allBut", "talkgroupDeny": ["1-"] }))]);
        assert_eq!(out.exit_code, EXIT_CONFIG);
        assert!(out.status().unwrap().1.starts_with("sys1's talkgroups: \"1-\" isn't a talkgroup"), "{:?}", out.status());
        // The form: the menu after the name on OpenMHz, its lists when they apply.
        let m = trunk_recorder_plugin::describe::<OpenMhz>();
        let s = m.system_config.unwrap();
        assert_eq!(s["x-order"], json!(["apiKey", "systemName", "talkgroupMode", "talkgroupAllow", "talkgroupDeny"]));
        // What a system can set again is one of its settings.
        assert!(m.system_overrides.iter().all(|k| m.config.as_ref().unwrap()["properties"].get(k).is_some()), "{:?}", m.system_overrides);
        // The server is the copy's: a system that needs another is another copy.
        // The server is the copy's: a system that needs another is another copy. So is what only an own server takes.
        assert_eq!(m.system_overrides, ["minUploadS"]);
        // Those can be set only while the server isn't OpenMHz.com: the form is told so.
        let props = &m.config.as_ref().unwrap()["properties"];
        for k in ["systemDetails", "healthReports", "transcripts"] {
            assert_eq!(props[k]["x-enabled-when"], json!({ "server": { "not": { "pattern": OPENMHZ_COM } } }), "{k}");
        }
        assert!(props["minUploadS"].get("x-enabled-when").is_none());
    }

    #[test]
    fn needs_a_key() {
        let dir = testing::temp_dir("openmhz");
        let out = testing::run::<OpenMhz>([hello(&dir, DEFAULT_SERVER, Value::Null)]);
        assert_eq!(out.exit_code, EXIT_CONFIG);
        assert!(out.status().unwrap().1.contains("API key"));
    }

    #[test]
    fn needs_m4a() {
        let dir = testing::temp_dir("openmhz");
        let mut h = testing::hello(&dir, Value::Null);
        h.systems[0].config = json!({ "apiKey": "good" });
        h.audio_formats = vec!["wav".into()];
        let out = testing::run::<OpenMhz>([HostMessage::Hello(h)]);
        assert_eq!(out.exit_code, EXIT_CONFIG);
        assert!(out.status().unwrap().1.contains("ffmpeg"));
    }

    #[test]
    fn systems_without_a_key_are_skipped() {
        let (dir, server) = (testing::temp_dir("openmhz"), openmhz());
        let mut call = testing::call(&dir, "sys2", 5);
        call.call.system_id = 2;
        let out = testing::run::<OpenMhz>([hello(&dir, server.url(), json!({ "apiKey": "good" })), HostMessage::CallConcluded(call)]);
        assert_eq!(out.results()[0].1, Outcome::Skipped);
        assert!(server.requests().is_empty());
    }

    /// A system sets its own shortest upload; the server is the copy's.
    #[test]
    fn a_system_sets_its_own_shortest_upload() {
        let (dir, server) = (testing::temp_dir("openmhz-min-own"), openmhz());
        let mut h = testing::hello(&dir, json!({ "server": server.url() }));
        h.systems[0].config = json!({ "apiKey": "good" });
        h.systems.push(SystemInfo {
            index: 1,
            id: 2,
            short_name: "sys2".into(),
            kind: SystemKind::P25,
            config: json!({ "apiKey": "good", "systemName": "sys1" }),
            settings: json!({ "minUploadS": 2.0 }),
            ..Default::default()
        });
        let out = testing::run::<OpenMhz>([
            HostMessage::Hello(h),
            HostMessage::CallConcluded(testing::call(&dir, "sys1", 101)),
            HostMessage::CallConcluded({
                let mut c = testing::call(&dir, "sys2", 202);
                c.call.system_id = 2;
                c.call.call_length_ms = 1500;
                c
            }),
        ]);
        let mut results = out.results();
        results.sort_by(|a, b| a.0.cmp(&b.0));
        let outcomes: Vec<Outcome> = results.into_iter().map(|r| r.1).collect();
        assert_eq!(outcomes, [Outcome::Ok, Outcome::Skipped]);
        // Every upload goes to the copy's server.
        assert_eq!(server.requests().len(), 1);
        assert_eq!(lane_of(DEFAULT_SERVER), "");
        assert_eq!(lane_of("http://127.0.0.1:9/x"), "127.0.0.1:9");
    }
}

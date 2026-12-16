//! One call to OpenMHz: `POST <server>/<system>/upload`, multipart, the way
//! Trunk Recorder's OpenMHz uploader sends it.

use std::path::Path;
use std::time::Duration;

use crate::report::Report;
use crate::transcripts::Answer;
use serde_json::{Value, json};
use trunk_recorder_plugin::health::Failure;
use trunk_recorder_plugin::{Attempt, CallRecord, Multipart};

pub struct Uploader {
    agent: ureq::Agent,
    server: String,
}

/// How telling a server something went.
pub enum Told {
    Yes,
    /// It won't take it: no use trying again.
    No,
    /// It won't take the key.
    Refused,
    /// It has no place for such a thing.
    NotThere,
    Later,
}

/// What OpenMHz needs to know about a call, besides its audio.
pub struct Upload<'a> {
    pub system: &'a str,
    pub api_key: &'a str,
    pub call: &'a CallRecord,
    pub audio: &'a Path,
}

pub fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        // OpenMHz answers refusals with a 500 and a message: read it.
        .http_status_as_error(false)
        .user_agent(concat!("trunk-pro-openmhz/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

impl Uploader {
    pub fn new(server: &str) -> Uploader {
        Uploader { agent: agent(Duration::from_secs(60)), server: server.trim_end_matches('/').to_string() }
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    /// Say what the system with this key is ([`crate::report`]).
    pub fn tell(&self, api_key: &str, report: &Report) -> Told {
        let url = format!("{}/v1/ingest/system", self.server);
        let body = serde_json::to_vec(report).unwrap_or_default();
        let r = self.agent.post(&url).header("Content-Type", "application/json").header("Authorization", format!("Bearer {api_key}")).send(&body);
        match r.map(|r| r.status().as_u16()) {
            Ok(200..=299) => Told::Yes,
            Ok(408 | 429 | 500..) | Err(_) => Told::Later,
            Ok(_) => Told::No,
        }
    }

    /// Send what was said in a call ([`crate::transcripts`]).
    pub fn transcript(&self, api_key: &str, body: &Value) -> Answer {
        let url = format!("{}/v1/ingest/transcript", self.server);
        let body = serde_json::to_vec(body).unwrap_or_default();
        let r = self.agent.post(&url).header("Content-Type", "application/json").header("Authorization", format!("Bearer {api_key}")).send(&body);
        let mut r = match r {
            Ok(r) => r,
            Err(e) => return Answer::Told(Told::Later, e.to_string()),
        };
        let status = r.status().as_u16();
        let text = r.body_mut().read_to_string().unwrap_or_default();
        let error = serde_json::from_str::<Value>(&text).map(|v| v["error"].clone()).unwrap_or_default();
        if error["code"] == "call_not_found" {
            return Answer::NoCall;
        }
        let what: String = error["message"].as_str().unwrap_or("").chars().take(200).collect();
        let why = if what.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {what}") };
        let told = match Failure::from_status(status, None) {
            None => Told::Yes,
            Some(f) if f.retry() => Told::Later,
            Some(Failure::Refused) => Told::Refused,
            Some(Failure::NotThere) => Told::NotThere,
            Some(_) => Told::No,
        };
        Answer::Told(told, why)
    }

    pub fn upload(&self, u: &Upload) -> Attempt {
        let audio = match std::fs::read(u.audio) {
            Ok(b) => b,
            Err(e) => return Attempt::Fail(format!("can't read its audio: {e}")),
        };
        let name = u.audio.file_name().map_or("call.m4a".into(), |n| n.to_string_lossy().into_owned());
        let (body, content_type) = form(u, &name, &audio);
        let url = format!("{}/{}/upload", self.server, u.system);
        let r = self.agent.post(&url).header("Content-Type", &content_type).send(&body);
        let mut resp = match r {
            Ok(r) => r,
            // Unreachable, timed out, …: try again later.
            Err(e) => return Attempt::Retry(e.to_string()),
        };
        let status = resp.status().as_u16();
        let retry_after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(str::to_string);
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        outcome(status, retry_after.as_deref(), &text, u.system, &self.server)
    }
}

/// What a response means.
fn outcome(status: u16, retry_after: Option<&str>, text: &str, system: &str, server: &str) -> Attempt {
    if status == 200 {
        let url = if server == crate::DEFAULT_SERVER { format!("https://openmhz.com/system/{system}") } else { String::new() };
        return Attempt::Done { url };
    }
    // OpenMHz's refusals (trunk-server backend/controllers/uploads.js): no use retrying.
    if text.contains("API Keys do not match") {
        return Attempt::Fail(format!("OpenMHz refused the API key for {system}"));
    }
    if text.contains("ShortName does not exist") {
        return Attempt::Fail(format!("OpenMHz has no system named {system}"));
    }
    if text.contains("invalid filename") {
        return Attempt::Fail("OpenMHz refused the file: M4A or MP3 only".into());
    }
    // OpenMHz answered and turned it away, as it means to (it doesn't take that talkgroup).
    if text.contains("Talkgroup does not exist") {
        return Attempt::Declined("talkgroup unknown to OpenMHz".into());
    }
    let what = text.trim().lines().next().unwrap_or("").chars().take(200).collect::<String>();
    let why = if what.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {what}") };
    // Any other 500 (OpenMHz's errors) is tried again, as a 5xx is.
    Attempt::from_status(status, retry_after, why)
}

/// The multipart body, and its content type.
fn form(u: &Upload, file_name: &str, audio: &[u8]) -> (Vec<u8>, String) {
    let c = u.call;
    let sources: Vec<_> = c
        .src_list
        .iter()
        .map(|s| {
            let tag = if s.tag.is_empty() { &s.tag_ota } else { &s.tag };
            json!({ "pos": (s.pos * 100.0).round() / 100.0, "src": s.src, "tag": tag })
        })
        .collect();
    // (Trunk Recorder sends a patch list only when the call was patched.)
    let patches: &[u32] = if c.patched_talkgroups.len() > 1 { &c.patched_talkgroups } else { &[] };
    let fields = [
        ("freq", c.freq.to_string()),
        ("error_count", c.error_count().to_string()),
        ("spike_count", c.spike_count().to_string()),
        ("start_time", c.start_time.to_string()),
        ("stop_time", c.stop_time.to_string()),
        ("call_length", format!("{:.0}", c.call_length)),
        ("talkgroup_num", c.talkgroup.to_string()),
        ("emergency", (c.emergency as u8).to_string()),
        ("api_key", u.api_key.to_string()),
        ("patch_list", serde_json::to_string(&patches).unwrap_or_default()),
        ("source_list", serde_json::to_string(&sources).unwrap_or_default()),
    ];
    let mut form = Multipart::new().file("call", file_name, "application/octet-stream", audio);
    for (name, value) in fields {
        form = form.text(name, value);
    }
    form.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses() {
        let s = "https://api.openmhz.com";
        assert!(matches!(outcome(200, None, "", "dcfd", s), Attempt::Done { url } if url == "https://openmhz.com/system/dcfd"));
        assert!(matches!(outcome(500, None, "API Keys do not match!\n", "dcfd", s), Attempt::Fail(_)));
        assert!(matches!(outcome(500, None, "ShortName does not exist: dcfd\n", "dcfd", s), Attempt::Fail(_)));
        assert!(matches!(outcome(500, None, "Talkgroup does not exist, skipping.\n", "dcfd", s), Attempt::Declined(_)));
        assert!(matches!(outcome(500, None, "Error parsing sourcelist", "dcfd", s), Attempt::Retry(_)));
        assert!(matches!(outcome(502, None, "", "dcfd", s), Attempt::Retry(_)));
        assert!(matches!(outcome(404, None, "", "dcfd", s), Attempt::Fail(_)));
        assert!(matches!(outcome(429, None, "", "dcfd", s), Attempt::Retry(_)));
        // Busy, and it said for how long: waited on.
        assert!(matches!(outcome(503, Some("120"), "", "dcfd", s), Attempt::Wait(_, w) if w.as_secs() == 120));
        assert!(matches!(outcome(408, None, "", "dcfd", s), Attempt::Retry(_)));
    }
}

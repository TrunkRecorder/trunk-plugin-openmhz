//! What each system is, told to its server: `POST <server>/v1/ingest/system`, so the person who
//! signed it up there needn't know its WACN or system ID. Trunk Server Pro takes it; a server that
//! doesn't have it answers 404, and isn't asked again until recording next starts. OpenMHz.com is
//! never asked. Calls upload the same whatever comes of it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use trunk_recorder_plugin::{Host, SiteScope, SystemKind};

use crate::upload::{Told, Uploader};

/// Waits between tries when the server can't be reached.
const RETRY_AFTER: [Duration; 4] = [Duration::from_secs(10), Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(900)];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wacn: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sysid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ran: Option<u8>,
}

impl Report {
    pub fn kind(kind: SystemKind) -> Report {
        Report { kind: kind.name(), wacn: None, sysid: None, ran: None }
    }

    /// What a site's control channel says its system is: the ids that identify its kind once all
    /// of them have been heard, until then the kind alone.
    pub fn of(site: &SiteScope) -> Report {
        let (kind, id) = (Report::kind(site.protocol), &site.identity);
        match (site.protocol, id.wacn, id.sys_id, id.ran) {
            (SystemKind::P25, Some(wacn), Some(sysid), _) => Report { wacn: Some(wacn), sysid: Some(sysid), ..kind },
            (SystemKind::Smartnet, _, Some(sysid), _) => Report { sysid: Some(sysid), ..kind },
            (SystemKind::Nxdn, _, Some(sysid), Some(ran)) => Report { sysid: Some(sysid), ran: Some(ran), ..kind },
            _ => kind,
        }
    }

    fn identified(&self) -> bool {
        self.sysid.is_some()
    }
}

/// Tells each OpenMHz system what it is: its kind, then (once heard) its identity, each once a run.
pub struct Reporter {
    host: Host,
    /// By server and API key: whether its identity has been told, or only its kind.
    told: HashMap<(String, String), bool>,
}

impl Reporter {
    pub fn new(host: Host) -> Reporter {
        Reporter { host, told: HashMap::new() }
    }

    /// Tell the system `name` with this key what it is, unless it has been. Sent from a thread of its own.
    pub fn tell(&mut self, uploader: &Arc<Uploader>, name: &str, api_key: &str, report: Report) {
        let key = (uploader.server().to_string(), api_key.to_string());
        if self.told.get(&key).is_some_and(|&identified| identified || !report.identified()) {
            return;
        }
        self.told.insert(key, report.identified());
        let (host, uploader, name, api_key) = (self.host.clone(), uploader.clone(), name.to_string(), api_key.to_string());
        std::thread::spawn(move || {
            for wait in RETRY_AFTER.iter().map(Some).chain([None]) {
                match uploader.tell(&api_key, &report) {
                    Told::Yes => return host.info(format!("told the server what {name} is: {}", serde_json::to_string(&report).unwrap_or_default())),
                    // It doesn't take reports, or not this one: calls go on without.
                    Told::No | Told::Refused | Told::NotThere => return,
                    Told::Later => {}
                }
                let Some(wait) = wait else { return };
                std::thread::sleep(*wait);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trunk_recorder_plugin::SiteIdentity;

    #[test]
    fn identified_once_all_its_ids_are_heard() {
        let site = |protocol, identity| SiteScope { protocol, identity, ..Default::default() };
        let json = |s| serde_json::to_value(Report::of(&s)).unwrap();
        let p25 = SiteIdentity { wacn: Some(0xBEE00), ..Default::default() };
        assert_eq!(json(site(SystemKind::P25, p25)), serde_json::json!({ "kind": "p25" }));
        let p25 = SiteIdentity { sys_id: Some(0x3AB), nac: Some(0x3A0), ..p25 };
        assert_eq!(json(site(SystemKind::P25, p25)), serde_json::json!({ "kind": "p25", "wacn": 0xBEE00, "sysid": 0x3AB }));
        let smartnet = SiteIdentity { sys_id: Some(0x2A3C), ..Default::default() };
        assert_eq!(json(site(SystemKind::Smartnet, smartnet)), serde_json::json!({ "kind": "smartnet", "sysid": 0x2A3C }));
        let nxdn = SiteIdentity { ran: Some(5), ..Default::default() };
        assert_eq!(json(site(SystemKind::Nxdn, nxdn)), serde_json::json!({ "kind": "nxdn" }));
        let dmr = SiteIdentity { network: Some(9), color_code: Some(1), ..Default::default() };
        assert_eq!(json(site(SystemKind::Dmr, dmr)), serde_json::json!({ "kind": "dmr" }));
    }
}

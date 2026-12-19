use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceInfo};
use uuid::Uuid;

pub const MDNS_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

#[must_use]
pub fn format_mdns_hostname(session_id: Uuid) -> String {
    let bytes = session_id.as_bytes();
    format!("lanpipe-{:02x}{:02x}.local", bytes[14], bytes[15])
}

#[must_use]
pub fn mdns_service_type(tls: bool) -> &'static str {
    if tls {
        "_https._tcp.local."
    } else {
        "_http._tcp.local."
    }
}

/// Announces the active `lanpipe` session via RFC 6762 mDNS (`FR-2.3`) and unregisters
/// cleanly during graceful shutdown (`NFR-6`).
pub struct MdnsAnnouncer {
    daemon: ServiceDaemon,
    fullname: String,
    hostname: String,
}

impl MdnsAnnouncer {
    pub fn start(session_id: Uuid, tls: bool, ip: IpAddr, port: u16) -> Result<Self, String> {
        let hostname = format_mdns_hostname(session_id);
        let host_fqdn = format!("{hostname}.");
        let instance_name = hostname.trim_end_matches(".local");
        let service_type = mdns_service_type(tls);

        let daemon =
            ServiceDaemon::new().map_err(|err| format!("failed to start mDNS daemon: {err}"))?;
        let info = ServiceInfo::new(
            service_type,
            instance_name,
            &host_fqdn,
            ip,
            port,
            None::<HashMap<String, String>>,
        )
        .map_err(|err| format!("failed to construct mDNS service record: {err}"))?;
        let fullname = info.get_fullname().to_owned();

        daemon
            .register(info)
            .map_err(|err| format!("failed to register mDNS service: {err}"))?;

        Ok(Self {
            daemon,
            fullname,
            hostname,
        })
    }

    #[must_use]
    pub fn hostname(&self) -> &str {
        &self.hostname
    }

    pub fn shutdown(self) {
        if let Ok(rx) = self.daemon.unregister(&self.fullname) {
            let _ = rx.recv_timeout(MDNS_SHUTDOWN_TIMEOUT);
        }
        if let Ok(rx) = self.daemon.shutdown() {
            let _ = rx.recv_timeout(MDNS_SHUTDOWN_TIMEOUT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_mdns_hostname_and_service_type() {
        let id = Uuid::from_bytes([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 0xa4, 0xf2]);
        assert_eq!(format_mdns_hostname(id), "lanpipe-a4f2.local");
        assert_eq!(mdns_service_type(false), "_http._tcp.local.");
        assert_eq!(mdns_service_type(true), "_https._tcp.local.");
    }
}

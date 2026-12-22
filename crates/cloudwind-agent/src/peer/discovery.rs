use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use mdns_sd::{DaemonStatus, IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};

use super::{
    pairing::{valid_hex, Device},
    PeerOs,
};

const SERVICE: &str = "_slipstream._tcp.local.";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Nearby {
    pub fullname: String,
    pub id: String,
    pub name: String,
    pub os: PeerOs,
    pub endpoints: Vec<SocketAddr>,
    pub add: Option<String>,
}

pub(super) struct Discovery {
    allowed: bool,
    daemon: Option<ServiceDaemon>,
    advertised: Option<(String, u16, Vec<Ipv4Addr>, Option<String>)>,
    pub events: Option<flume::Receiver<ServiceEvent>>,
    pub nearby: BTreeMap<String, Nearby>,
}

impl Discovery {
    pub fn new(allowed: bool) -> Self {
        Self {
            allowed,
            daemon: None,
            advertised: None,
            events: None,
            nearby: BTreeMap::new(),
        }
    }

    pub fn available(&self) -> bool {
        self.daemon.is_some()
    }

    fn open(&mut self) -> Option<&ServiceDaemon> {
        if self.daemon.is_none() && self.allowed {
            let daemon = ServiceDaemon::new().ok()?;
            let configured = daemon.set_ip_check_interval(0).is_ok()
                && daemon.disable_interface(IfKind::IPv6).is_ok()
                && matches!(
                    daemon.status().ok().and_then(|rx| rx.recv_timeout(Duration::from_millis(250)).ok()),
                    Some(DaemonStatus::Running(state)) if state.ipv4_socket().is_bound()
                );
            if !configured {
                let _ = daemon.shutdown();
                return None;
            }
            self.daemon = Some(daemon);
        }
        self.daemon.as_ref()
    }

    pub fn refresh(
        &mut self,
        device: &Device,
        port: u16,
        addresses: &[Ipv4Addr],
        wake: bool,
        add: Option<String>,
    ) {
        let desired = (device.name.clone(), port, addresses.to_vec(), add.clone());
        if !wake && self.advertised.as_ref() == Some(&desired) && self.available() {
            return;
        }
        let instance = format!("slipstream-{}", &device.id[..12]);
        let fullname = format!("{instance}.{SERVICE}");
        if wake
            || self
                .advertised
                .as_ref()
                .is_some_and(|(_, _, old, _)| old != addresses)
        {
            // Reopen multicast memberships after interface changes. The mdns-sd interface timer
            // stays disabled while this application owns the filtered address list.
            self.close();
        } else if addresses.is_empty() && self.advertised.is_some() {
            if let Some(daemon) = &self.daemon {
                let _ = daemon.unregister(&fullname);
            }
        }
        let Some(daemon) = self.open() else { return };
        if !addresses.is_empty() {
            let mut name = device.name.as_str();
            if name.len() > 63 {
                let end = (0..=63)
                    .rev()
                    .find(|&idx| name.is_char_boundary(idx))
                    .unwrap();
                name = &name[..end];
            }
            let os = match device.os {
                PeerOs::Windows => "windows",
                PeerOs::Macos => "macos",
                _ => "linux",
            };
            let mut props = vec![
                ("v", "1"),
                ("id", device.id.as_str()),
                ("n", name),
                ("os", os),
            ];
            if let Some(add) = &add {
                props.push(("add", add));
            }
            let addresses: Vec<_> = addresses.iter().copied().map(IpAddr::V4).collect();
            let info = ServiceInfo::new(
                SERVICE,
                &instance,
                &format!("{instance}.local."),
                addresses.as_slice(),
                port,
                &props[..],
            );
            if !info.is_ok_and(|info| daemon.register(info).is_ok()) {
                self.close();
                return;
            }
        }
        self.advertised = Some(desired);
    }

    pub fn browse(&mut self, enabled: bool) {
        match (enabled, &self.daemon, &self.events) {
            (true, Some(daemon), None) => match daemon.browse(SERVICE) {
                Ok(events) => self.events = Some(events),
                Err(_) => self.close(),
            },
            (false, _, Some(_)) => {
                if let Some(daemon) = &self.daemon {
                    let _ = daemon.stop_browse(SERVICE);
                }
                self.events = None;
                self.nearby.clear();
            }
            _ => (),
        }
    }

    pub fn event(&mut self, event: ServiceEvent, local_id: &str) -> Option<(String, bool)> {
        match event {
            ServiceEvent::ServiceResolved(service) => {
                let id = service.get_property_val_str("id")?;
                if service.get_property_val_str("v") != Some("1")
                    || id == local_id
                    || !valid_hex(id, 64)
                    || service.get_port() == 0
                {
                    return None;
                }
                let name =
                    crate::paired_devices::clean_device_name(service.get_property_val_str("n")?)?;
                let os = match service.get_property_val_str("os")? {
                    "windows" => PeerOs::Windows,
                    "macos" => PeerOs::Macos,
                    "linux" => PeerOs::Linux,
                    _ => return None,
                };
                let mut addresses: Vec<_> = service
                    .get_addresses_v4()
                    .into_iter()
                    .filter(Ipv4Addr::is_private)
                    .collect();
                addresses.sort_unstable();
                let endpoints: Vec<_> = addresses
                    .into_iter()
                    .take(8)
                    .map(|ip| SocketAddrV4::new(ip, service.get_port()).into())
                    .collect();
                if endpoints.is_empty() {
                    return None;
                }
                let nearby = Nearby {
                    fullname: service.get_fullname().into(),
                    id: id.into(),
                    name,
                    os,
                    endpoints,
                    add: service
                        .get_property_val_str("add")
                        .filter(|value| valid_hex(value, 16))
                        .map(str::to_owned),
                };
                let interrupt = self
                    .nearby
                    .get(id)
                    .is_none_or(|previous| previous.endpoints != nearby.endpoints);
                self.nearby.insert(id.into(), nearby);
                Some((id.into(), interrupt))
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                let id = self
                    .nearby
                    .values()
                    .find(|peer| peer.fullname == fullname)?
                    .id
                    .clone();
                self.nearby.remove(&id);
                Some((id, false))
            }
            _ => None,
        }
    }

    pub fn close(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            // Wait for the old services' goodbye records before opening a new responder.
            if let Ok(done) = daemon.shutdown() {
                let _ = done.recv_timeout(Duration::from_millis(250));
            }
        }
        self.advertised = None;
        self.events = None;
        self.nearby.clear();
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.close();
    }
}

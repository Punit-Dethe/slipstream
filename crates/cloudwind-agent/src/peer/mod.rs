//! Sync with other computers running Slipstream (docs/DEVICE_SYNC.md).
//!
//! Two halves meet here. The *connection* half (identity, discovery, pairing, links) owns peers and
//! implements [`PeerConn`]. The *feed* half (what is sent and how it is received) implements
//! [`PeerFeed`] and knows nothing about addresses, pairing or retries.

mod client;
mod discovery;
#[cfg(feature = "shelf")]
pub(crate) mod library;
mod link;
pub(crate) mod members;
mod pairing;
mod routes;
pub(crate) mod sessions;
mod store;

pub(crate) use link::{NoopFeed, PeerManager};
pub(crate) use members::{key_id as member_key_id, MAX_LIST_BODY};
pub(crate) use members::{Kind as MemberKind, Member};
pub(crate) use pairing::Failure as MeshFailure;
#[allow(unused_imports)] // Imported by the incoming pairing UI.
pub(crate) use pairing::IncomingPair;
pub(crate) use routes::{handle_local, DeviceSyncPatch};

pub(crate) mod feed;
pub(crate) mod quick_send;
pub(crate) mod receive;

use std::{io::Read, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};

use crate::lan_http::Request;

pub(crate) const PROTOCOL: u32 = 1;
pub(crate) const PARKED_POLLS: usize = 8;

/// A paired computer, as the feed sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Peer {
    /// Lowercase hex SHA-256 of the peer's LAN certificate.
    pub id: String,
    pub name: String,
    pub os: PeerOs,
    /// This computer may send its clips to the peer.
    pub allow_send: bool,
    /// This computer takes clips from the peer.
    pub allow_receive: bool,
    /// Shared collections are kept the same on both computers.
    pub sync_collections: bool,
}

impl Peer {
    fn is_computer(&self) -> bool {
        matches!(self.os, PeerOs::Windows | PeerOs::Macos | PeerOs::Linux)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PeerOs {
    Windows,
    Macos,
    Linux,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PeerState {
    Connecting,
    Connected,
    Offline,
    NeedsPairing,
    Incompatible,
    Paused,
}

/// What the peer said about itself in the last `hello` (either direction).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RemoteStatus {
    pub accepts: bool,
    pub sends: bool,
    pub collections: bool,
    /// How far the peer has received from this computer.
    pub feed_cursor: Option<String>,
}

#[derive(Debug)]
pub(crate) enum PeerError {
    /// Not reachable, timed out or cut off. The link reconnects; transfers resume.
    Offline(std::io::Error),
    /// The peer no longer knows our token, or its certificate changed.
    NeedsPairing,
    AwaitingApproval,
    /// The link is shutting down (unpaired, sync switched off, exit).
    Stopped,
}

impl std::fmt::Display for PeerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline(e) => write!(f, "peer offline: {e}"),
            Self::NeedsPairing => f.write_str("peer needs pairing"),
            Self::AwaitingApproval => f.write_str("waiting for device confirmation"),
            Self::Stopped => f.write_str("peer link stopped"),
        }
    }
}

impl std::error::Error for PeerError {}

pub(crate) enum PeerBody<'a> {
    Empty,
    Json(&'a [u8]),
    Stream { len: u64, reader: &'a mut dyn Read },
}

/// Any HTTP status, including errors; only transport and auth failures are a [`PeerError`].
pub(crate) struct PeerResponse {
    pub status: u16,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub etag: Option<String>,
    pub body: Box<dyn Read + Send>,
}

/// Authenticated requests to one peer at its current address, over pinned TLS with keep-alive.
/// Each call blocks; concurrent calls use separate connections.
pub(crate) trait PeerConn: Send + Sync {
    /// Current record (permissions and name can change while the link runs).
    fn peer(&self) -> Peer;
    fn remote(&self) -> RemoteStatus;
    /// `path` starts after `/lan/v1/` and may carry a query. `idle` bounds the wait for response
    /// headers and for each read, so a long poll passes its own `wait` plus a margin.
    fn request(
        &self,
        method: &str,
        path: &str,
        body: PeerBody<'_>,
        idle: Duration,
    ) -> Result<PeerResponse, PeerError>;
    /// Fetch a blob starting at `offset`, using the same authenticated transport.
    fn request_range(
        &self,
        path: &str,
        offset: u64,
        idle: Duration,
    ) -> Result<PeerResponse, PeerError> {
        if offset == 0 {
            return self.request("GET", path, PeerBody::Empty, idle);
        }
        Err(PeerError::Offline(std::io::ErrorKind::Unsupported.into()))
    }
    /// Wake a Quick Send receiver when the feed advertises waiting work.
    fn outbox_ready(&self) {}
    fn stopped(&self) -> bool;
    /// Sleep that returns early (`true`) when the link stops.
    fn wait_stopped(&self, dur: Duration) -> bool;
}

/// The clip feed, called by the connection half.
pub(crate) trait PeerFeed: Send + Sync {
    /// Runs on the peer's link thread each time the peer becomes reachable by us, and again when
    /// permissions or settings change. Receives (long poll) until something fails or the link
    /// stops; with nothing to receive it returns `Ok` at once and the link keeps a 60 s hello.
    fn run(&self, conn: Arc<dyn PeerConn>) -> Result<(), PeerError>;

    /// Serves `/lan/v1/peer/feed`, `/lan/v1/peer/library` and `/lan/v1/peer/blob/*` for an authenticated peer. `route` is
    /// the path after `/lan/v1/peer/`. Returns `false` for a route it does not know.
    fn handle(&self, peer: &Peer, route: &str, req: &mut Request<'_>) -> bool;

    /// Whether the live clipboard may run at all, beyond its own switch.
    fn live_clips(&self) -> bool {
        true
    }

    /// Our receive cursor for `hello`.
    fn cursor_for(&self, peer_id: &str) -> Option<String>;

    /// The peer was unpaired: wake its parked poll, stop transfers, drop cursors and partials.
    fn forget(&self, peer_id: &str);

    /// Master switch, type switches or a permission changed: re-evaluate parked polls.
    fn settings_changed(&self);
}

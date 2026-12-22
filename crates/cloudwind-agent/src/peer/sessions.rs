use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{
    members::{session_input, Accounts, GroupKey, Member, Members, Stamp},
    pairing::{valid_hex, Failure},
    store::hash,
};

pub(super) const LEASE: Duration = Duration::from_secs(86_400);
const NONCE_TTL: Duration = Duration::from_secs(60);
const RATE_WINDOW: Duration = Duration::from_secs(60);
const LIMIT: usize = 512;
const TOKEN_PREFIX: &str = "ss1_";

#[derive(Serialize, Deserialize)]
pub(super) struct ChallengeRequest {
    pub id: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Challenge {
    pub nonce: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Login {
    pub id: String,
    pub nonce: String,
    pub sig: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member: Option<Member>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Lease {
    pub token: Zeroizing<String>,
    pub expires_in: u64,
    pub members: String,
    pub accounts: Option<String>,
    pub hub: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct MemberList {
    pub members: Vec<Member>,
    #[serde(default, skip_serializing_if = "Accounts::is_empty")]
    pub accounts: Accounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub: Option<GroupKey>,
}

impl MemberList {
    pub(super) fn for_device(members: &Members, id: &str, records: Vec<Member>) -> Self {
        Self {
            members: records,
            accounts: members.accounts(),
            hub: members.hub_for(id),
        }
    }
}

struct Nonce {
    id: String,
    deadline: Instant,
}

struct Token {
    id: String,
    deadline: Instant,
    removal: Option<Stamp>,
}

#[derive(Default)]
struct State {
    challenges: HashMap<String, Nonce>,
    tokens: HashMap<String, Token>,
    requests: VecDeque<(Instant, IpAddr)>,
}

#[derive(Default)]
pub(super) struct Sessions(Mutex<State>);

pub(super) fn is_session(bearer: &str) -> bool {
    bearer.strip_prefix(TOKEN_PREFIX).is_some()
}

fn random() -> [u8; 32] {
    let mut data = [0; 32];
    cloudwind_core::fill_random(&mut data);
    data
}

fn rate(state: &mut State, source: IpAddr, now: Instant) -> Result<(), Failure> {
    while state
        .requests
        .front()
        .is_some_and(|(time, _)| now.saturating_duration_since(*time) >= RATE_WINDOW)
    {
        state.requests.pop_front();
    }
    if state.requests.len() >= 240
        || state
            .requests
            .iter()
            .filter(|(_, ip)| *ip == source)
            .count()
            >= 60
    {
        return Err(Failure::new(429, "rate_limited"));
    }
    state.requests.push_back((now, source));
    Ok(())
}

impl Sessions {
    pub fn challenge(
        &self,
        id: &str,
        source: IpAddr,
        now: Instant,
        members: &Members,
    ) -> Result<Challenge, Failure> {
        let mut state = self.0.lock().unwrap();
        rate(&mut state, source, now)?;
        if !valid_hex(id, 64) {
            return Err(Failure::new(400, "bad_request"));
        }
        if !members.joined() {
            return Err(Failure::new(401, "unknown_device"));
        }
        state.challenges.retain(|_, nonce| nonce.deadline > now);
        if state.challenges.len() >= LIMIT {
            return Err(Failure::new(429, "rate_limited"));
        }
        let nonce = STANDARD.encode(random());
        state.challenges.insert(
            nonce.clone(),
            Nonce {
                id: id.into(),
                deadline: now + NONCE_TTL,
            },
        );
        Ok(Challenge { nonce })
    }

    pub fn login(
        &self,
        login: Login,
        source: IpAddr,
        now: Instant,
        members: &Members,
    ) -> Result<(Lease, Member, bool), Failure> {
        {
            let mut state = self.0.lock().unwrap();
            rate(&mut state, source, now)?;
            let nonce = state.challenges.remove(&login.nonce);
            if !nonce.is_some_and(|nonce| nonce.deadline > now && nonce.id == login.id) {
                return Err(Failure::new(401, "bad_signature"));
            }
        }
        let known = members.get(&login.id);
        if !members.joined() {
            return Err(Failure::new(401, "unknown_device"));
        }
        let removed = known.as_ref().is_some_and(|member| !member.live());
        let candidate = known
            .as_ref()
            .or(login.member.as_ref())
            .filter(|member| member.id == login.id)
            .ok_or_else(|| Failure::new(401, "unknown_device"))?;
        if !candidate.verify(
            session_input(&members.key.id, &login.id, &login.nonce).as_bytes(),
            &login.sig,
        ) {
            return Err(Failure::new(401, "bad_signature"));
        }
        let admitted = known.is_none() || removed;
        let member = if let Some(known) = known.filter(Member::live) {
            known
        } else {
            let denied = || {
                let mut failure =
                    Failure::new(401, if removed { "removed" } else { "unknown_device" });
                // The caller has proved that this is its own record.
                failure.members = members.removal(&login.id);
                failure
            };
            let candidate = login
                .member
                .as_ref()
                .filter(|member| member.id == login.id)
                .ok_or_else(denied)?;
            members
                .accept_caller(candidate)
                .map_err(|_| Failure::new(500, "member_store_unavailable"))?
                .ok_or_else(denied)?
        };
        let token = Zeroizing::new(format!("{TOKEN_PREFIX}{}", STANDARD.encode(random())));
        let mut state = self.0.lock().unwrap();
        state.tokens.retain(|_, lease| lease.deadline > now);
        if state.tokens.len() >= LIMIT {
            return Err(Failure::new(429, "rate_limited"));
        }
        state.tokens.insert(
            hash(token.as_bytes()),
            Token {
                id: member.id.clone(),
                deadline: now + LEASE,
                removal: member.removed.as_ref().map(|record| record.t.clone()),
            },
        );
        Ok((
            Lease {
                token,
                expires_in: LEASE.as_secs(),
                members: members.digest(),
                accounts: Some(members.accounts_digest()),
                hub: members.hub_name(),
            },
            member,
            admitted,
        ))
    }

    pub fn authorize(
        &self,
        token: &str,
        now: Instant,
        members: &Members,
    ) -> Result<Member, Failure> {
        if token.len() != TOKEN_PREFIX.len() + 44 || !is_session(token) {
            return Err(Failure::new(401, "session_expired"));
        }
        if !members.joined() {
            return Err(Failure::new(401, "unknown_device"));
        }
        let state = self.0.lock().unwrap();
        let lease = state
            .tokens
            .get(&hash(token.as_bytes()))
            .filter(|lease| lease.deadline > now)
            .ok_or_else(|| Failure::new(401, "session_expired"))?;
        members
            .get(&lease.id)
            .filter(|member| {
                member.live()
                    && member.removed.as_ref().map(|record| &record.t) == lease.removal.as_ref()
            })
            .ok_or_else(|| Failure::new(401, "removed"))
    }
}

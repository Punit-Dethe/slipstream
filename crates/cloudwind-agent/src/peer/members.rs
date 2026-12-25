//! Signed, replicated device membership and the shared join rules.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Result};
use cloudwind_core::base64::{engine::general_purpose::STANDARD, Engine};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, SubjectPublicKeyInfoDer},
    sign::Signer,
    SignatureScheme,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use webpki::{ring, EndEntityCert, RawPublicKeyEntity};
use zeroize::Zeroizing;

use crate::paired_devices::{clean_device_name, PushRegistration};

use super::{pairing::valid_hex, store::hash};

#[cfg(feature = "shelf")]
mod cloud;
#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "shelf"))]
pub(crate) use cloud::fixture_case;
#[cfg(feature = "shelf")]
pub(crate) use cloud::{read_members, valid_introduction, ReaderCase};

pub(crate) const LIMIT: usize = 128;
pub(crate) const MAX_LIST_BODY: u64 = 2 << 20;
/// A clock may be a day ahead. What is stamped later than that does not count.
const MAX_FUTURE_MS: u64 = 24 * 60 * 60 * 1000;
/// How long to wait for the new key after a removal before making it here.
const KEY_WAIT_MS: u64 = 60 * 60 * 1000;

const SCHEMES: &[SignatureScheme] = &[
    SignatureScheme::ECDSA_NISTP256_SHA256,
    SignatureScheme::ECDSA_NISTP384_SHA384,
    SignatureScheme::ED25519,
    SignatureScheme::RSA_PKCS1_SHA256,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Computer,
    Phone,
}

impl Kind {
    fn wire(self) -> &'static str {
        match self {
            Self::Computer => "computer",
            Self::Phone => "phone",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct Stamp(pub String);

impl Stamp {
    fn valid(&self, by: &str) -> bool {
        self.valid_version() && self.0.get(18..) == by.get(..16)
    }

    fn valid_version(&self) -> bool {
        let Some((ms, rest)) = self.0.split_once('-') else {
            return false;
        };
        let Some((counter, owner)) = rest.split_once('-') else {
            return false;
        };
        valid_hex(ms, 12) && valid_hex(counter, 4) && valid_hex(owner, 16)
    }

    fn clock(&self) -> u64 {
        self.0
            .get(..12)
            .and_then(|ms| u64::from_str_radix(ms, 16).ok())
            .unwrap_or_default()
    }

    fn counter(&self) -> u16 {
        self.0
            .get(13..17)
            .and_then(|counter| u16::from_str_radix(counter, 16).ok())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Name {
    pub v: String,
    pub(super) t: Stamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Attestation {
    pub by: String,
    pub t: Stamp,
    pub sig: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Member {
    pub id: String,
    pub kind: Kind,
    pub os: String,
    pub key: String,
    pub name: Name,
    pub addrs: Vec<Ipv4Addr>,
    pub port: u16,
    pub push: Option<PushRegistration>,
    pub(super) added: Attestation,
    pub(super) removed: Option<Attestation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) profile: Option<Attestation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    grants: Vec<Attestation>,
}

// Addresses and wake tokens stay out of logs.
impl std::fmt::Debug for Member {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Member({})", self.id)
    }
}

impl Member {
    pub fn live(&self) -> bool {
        self.removed
            .as_ref()
            .is_none_or(|removed| self.added.t > removed.t)
    }

    fn active_at(&self, stamp: &Stamp) -> bool {
        self.live()
            || self
                .removed
                .as_ref()
                .is_some_and(|removed| *stamp < removed.t)
    }

    fn newest(&self) -> &Stamp {
        [&self.added.t, &self.name.t]
            .into_iter()
            .chain(self.removed.iter().map(|removed| &removed.t))
            .chain(self.profile.iter().map(|profile| &profile.t))
            .max()
            .unwrap()
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn keep_own_removal(&mut self) {
        if self
            .removed
            .as_ref()
            .is_some_and(|proof| proof.by != self.id)
        {
            self.removed = None;
        }
    }

    /// What decides membership; the name and the other profile values do not.
    fn membership_floor(&self) -> &Stamp {
        self.admissions()
            .chain(&self.removed)
            .map(|proof| &proof.t)
            .max()
            .unwrap()
    }

    /// Whether anything in this record is stamped after `latest`.
    fn ahead(&self, latest: u64) -> bool {
        self.admissions()
            .chain(&self.removed)
            .chain(&self.profile)
            .map(|proof| &proof.t)
            .chain([&self.name.t])
            .any(|t| t.clock() > latest)
    }

    /// Drops what is stamped after `latest`. A record without any admission left keeps an
    /// unsigned one at time zero: it admits nobody, but a removal stays on record.
    fn forget_ahead(&mut self, latest: u64) {
        let counts = |t: &Stamp| t.clock() <= latest;
        self.grants.retain(|grant| counts(&grant.t));
        if !counts(&self.added.t) {
            let next = self
                .grants
                .iter()
                .enumerate()
                .max_by_key(|(_, grant)| (&grant.t, &grant.by))
                .map(|(index, _)| index);
            self.added = match next {
                Some(index) => self.grants.remove(index),
                None => Attestation {
                    by: self.id.clone(),
                    t: Stamp(format!("{:012x}-{:04x}-{}", 0, 0, &self.id[..16])),
                    sig: String::new(),
                },
            };
        }
        if self.removed.as_ref().is_some_and(|proof| !counts(&proof.t)) {
            self.removed = None;
        }
        if !counts(&self.name.t) || self.profile.as_ref().is_some_and(|p| !counts(&p.t)) {
            blank_profile(self);
        }
    }

    pub(super) fn valid(&self) -> bool {
        let os = match self.kind {
            Kind::Computer => matches!(self.os.as_str(), "windows" | "macos" | "linux"),
            Kind::Phone => matches!(self.os.as_str(), "android" | "ios"),
        };
        os && valid_key(self.kind, &self.id, &self.key)
            && self.added.t.valid_version()
            && valid_hex(&self.added.by, 64)
    }

    pub fn verify(&self, message: &[u8], signature: &str) -> bool {
        verify(self.kind, &self.key, message, signature)
    }

    fn signed_by(&self, signer: &Self) -> bool {
        self.valid_grant(&self.added, signer)
    }

    fn valid_grant(&self, grant: &Attestation, signer: &Self) -> bool {
        signer.kind == Kind::Computer
            && grant.by == signer.id
            && grant.t.valid_version()
            && signer.verify(
                addition_input(&self.id, self.kind, &grant.t).as_bytes(),
                &grant.sig,
            )
    }

    fn signed_removal(&self, removal: &Attestation, signer: &Self) -> bool {
        removal.t.valid(&removal.by)
            && signer.verify(removal_input(&self.id, &removal.t).as_bytes(), &removal.sig)
    }

    fn pairing_removal(&self, records: &BTreeMap<String, Member>) -> Option<Attestation> {
        self.removed
            .as_ref()
            .filter(|removal| {
                if removal.by == self.id {
                    self.signed_removal(removal, self)
                } else {
                    records.get(&removal.by).is_some_and(|signer| {
                        signer.active_at(&removal.t) && self.signed_removal(removal, signer)
                    })
                }
            })
            .cloned()
    }

    fn admissions(&self) -> impl Iterator<Item = &Attestation> {
        std::iter::once(&self.added).chain(self.grants.iter().take(LIMIT))
    }

    fn keep_grant(&mut self, mut grant: Attestation) {
        if self
            .admissions()
            .any(|old| old.by == grant.by && old.t >= grant.t)
        {
            return;
        }
        if (&grant.t, &grant.by) > (&self.added.t, &self.added.by) {
            std::mem::swap(&mut self.added, &mut grant);
        }
        if grant.by == self.added.by || grant.sig.is_empty() {
            self.grants.retain(|old| old.by != self.added.by);
            return;
        }
        self.grants
            .retain(|old| old.by != grant.by && old.by != self.added.by);
        self.grants.push(grant);
        self.grants.sort_by(|a, b| a.by.cmp(&b.by));
    }
}

pub(crate) fn key_id(kind: Kind, key: &str) -> Option<String> {
    let bytes = decode_key(key)?;
    match kind {
        Kind::Computer => EndEntityCert::try_from(&CertificateDer::from(bytes.as_slice()))
            .ok()
            .map(|_| hash(&bytes)),
        Kind::Phone => {
            RawPublicKeyEntity::try_from(&SubjectPublicKeyInfoDer::from(bytes.as_slice()))
                .ok()
                .map(|_| hash(&bytes))
        }
    }
}

fn valid_key(kind: Kind, id: &str, key: &str) -> bool {
    key_id(kind, key).as_deref() == Some(id)
}

fn decode_key(key: &str) -> Option<Vec<u8>> {
    if key.len() > 8192 {
        return None;
    }
    STANDARD.decode(key).ok()
}

fn verify(kind: Kind, key: &str, message: &[u8], sig: &str) -> bool {
    if sig.len() > 1500 {
        return false;
    }
    let (Some(key), Ok(sig)) = (decode_key(key), STANDARD.decode(sig)) else {
        return false;
    };
    match kind {
        Kind::Computer => {
            let der = CertificateDer::from(key.as_slice());
            EndEntityCert::try_from(&der).is_ok_and(|cert| {
                [
                    ring::ECDSA_P256_SHA256,
                    ring::ECDSA_P384_SHA384,
                    ring::ED25519,
                    ring::RSA_PKCS1_2048_8192_SHA256,
                    ring::RSA_PKCS1_2048_8192_SHA256_ABSENT_PARAMS,
                ]
                .into_iter()
                .any(|alg| cert.verify_signature(alg, message, &sig).is_ok())
            })
        }
        Kind::Phone => {
            let der = SubjectPublicKeyInfoDer::from(key.as_slice());
            RawPublicKeyEntity::try_from(&der).is_ok_and(|key| {
                key.verify_signature(ring::ECDSA_P256_SHA256, message, &sig)
                    .is_ok()
            })
        }
    }
}

pub(super) struct LocalKey {
    pub id: String,
    pub key: String,
    signer: Box<dyn Signer>,
}

impl LocalKey {
    pub fn from_identity(identity: &crate::lan::Identity) -> Result<Arc<Self>> {
        let cert = crate::lan::pem_to_der(&identity.cert_pem)?;
        let private = Zeroizing::new(crate::lan::pem_to_der(&identity.key_pem)?);
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private.as_slice()));
        let signer = rustls::crypto::ring::sign::any_supported_type(&der)?
            .choose_scheme(SCHEMES)
            .ok_or_else(|| anyhow::anyhow!("unsupported LAN signing key"))?;
        let key = Arc::new(Self {
            id: hash(&cert),
            key: STANDARD.encode(cert),
            signer,
        });
        let message = b"slipstream-local-key/1";
        ensure!(
            verify(Kind::Computer, &key.key, message, &key.sign(message)?),
            "LAN signing key does not match the certificate"
        );
        Ok(key)
    }

    pub fn sign(&self, message: &[u8]) -> Result<String> {
        Ok(STANDARD.encode(self.signer.sign(message)?))
    }
}

pub(super) fn session_input(server: &str, client: &str, nonce: &str) -> String {
    format!("slipstream-session/1\n{server}\n{client}\n{nonce}")
}

fn addition_input(id: &str, kind: Kind, stamp: &Stamp) -> String {
    format!("slipstream-member/1\n{id}\n{}\n{}", kind.wire(), stamp.0)
}

fn removal_input(id: &str, stamp: &Stamp) -> String {
    format!("slipstream-remove/1\n{id}\n{}", stamp.0)
}

fn profile_input(member: &Member, stamp: &Stamp) -> Vec<u8> {
    // Declare the field order independent of Rust struct layout and JSON object key order.
    let push = member
        .push
        .as_ref()
        .map(|p| (&p.fcm_token, &p.ticket, p.updated_at));
    let values =
        serde_json::to_vec(&(&member.os, &member.name.v, &member.addrs, member.port, push))
            .expect("member profile values serialize");
    let mut input = format!("slipstream-profile/1\n{}\n{}\n", member.id, stamp.0).into_bytes();
    input.extend(values);
    input
}

fn valid_profile(member: &Member, list: &BTreeMap<String, Member>) -> bool {
    let Some(profile) = &member.profile else {
        return false;
    };
    let signer = if profile.by == member.id {
        Some(member)
    } else {
        list.get(&profile.by)
    };
    member.addrs.len() <= 8
        && member.name.t == profile.t
        && clean_device_name(&member.name.v).as_deref() == Some(&member.name.v)
        && member.push.as_ref().is_none_or(|p| {
            PushRegistration::new(&p.fcm_token, &p.ticket, p.updated_at).as_ref() == Some(p)
        })
        && profile.t.valid(&profile.by)
        && signer.is_some_and(|signer| {
            (signer.id == member.id || signer.kind == Kind::Computer)
                && signer.active_at(&profile.t)
                && signer.verify(&profile_input(member, &profile.t), &profile.sig)
        })
}

fn set_profile(target: &mut Member, source: &Member) {
    target.os.clone_from(&source.os);
    target.name.clone_from(&source.name);
    target.addrs.clone_from(&source.addrs);
    target.port = source.port;
    target.push.clone_from(&source.push);
    target.profile.clone_from(&source.profile);
}

fn blank_profile(member: &mut Member) {
    member.name = Name {
        v: if member.kind == Kind::Phone {
            "Phone"
        } else {
            "Computer"
        }
        .into(),
        t: member.added.t.clone(),
    };
    member.addrs.clear();
    member.port = 0;
    member.push = None;
    member.profile = None;
}

/// The offered records without what is stamped after `latest`.
fn counting(records: &[Member], latest: u64) -> Cow<'_, [Member]> {
    if !records.iter().any(|member| member.ahead(latest)) {
        return Cow::Borrowed(records);
    }
    let mut records = records.to_vec();
    for member in records.iter_mut().filter(|member| member.valid()) {
        member.forget_ahead(latest);
    }
    Cow::Owned(records)
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    accounts: Accounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hub: Option<SealedGroupKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired: Option<RetiredKey>,
    records: BTreeMap<String, Member>,
    #[serde(default)]
    upgrades: BTreeMap<String, String>,
    #[serde(default)]
    clock_ms: u64,
    #[serde(default)]
    clock_counter: u16,
    #[serde(default, skip_serializing_if = "is_zero")]
    clock_offset: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct GroupKey {
    pub(crate) name: String,
    pub(crate) key: Zeroizing<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SealedGroupKey {
    name: String,
    sealed: String,
}

/// A removed device still knows the key with this name and the ones before it.
#[derive(Clone, Serialize, Deserialize)]
struct RetiredKey {
    name: String,
    since: u64,
}

impl GroupKey {
    /// The number of a key is at most the seconds since 1970 at the latest time that counts.
    /// Every device has the same limit, and it always leaves room for the next key.
    pub(crate) fn counts(name: &str, latest: u64) -> bool {
        Self::generation(name).is_some_and(|generation| u64::from(generation) <= latest / 1000)
    }

    pub(crate) fn generation(name: &str) -> Option<u32> {
        let (generation, suffix) = name.split_once('-')?;
        if !valid_hex(generation, 8) || !valid_hex(suffix, 32) {
            return None;
        }
        u32::from_str_radix(generation, 16)
            .ok()
            .filter(|value| *value != 0)
    }

    pub(crate) fn open(&self) -> Option<Zeroizing<[u8; 32]>> {
        Self::generation(&self.name)?;
        let encoded = Zeroizing::new(STANDARD.decode(self.key.as_bytes()).ok()?);
        Some(Zeroizing::new(encoded.as_slice().try_into().ok()?))
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn fresh(generation: u32) -> Self {
        let mut raw = Zeroizing::new([0; 32]);
        cloudwind_core::fill_random(&mut *raw);
        Self {
            name: format!("{generation:08x}-{:032x}", rand::random::<u128>()),
            key: Zeroizing::new(STANDARD.encode(&*raw)),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct MemberAccount {
    v: Option<String>,
    t: Stamp,
}

pub(crate) type Accounts = BTreeMap<String, MemberAccount>;

pub(crate) fn account_id(permission_id: &str) -> String {
    hash(format!("slipstream-account/1\n{permission_id}").as_bytes())
}

fn accounts_digest(accounts: &Accounts) -> String {
    let mut digest = Sha256::new();
    for (id, account) in accounts {
        digest.update(format!("{id} {}\n", account.t.0));
    }
    format!("{:x}", digest.finalize())
}

fn valid_account(id: &str, account: &MemberAccount) -> bool {
    account.t.valid(id) && account.v.as_ref().is_none_or(|value| valid_hex(value, 64))
}

fn group_account(accounts: &Accounts, live: impl Fn(&str) -> bool) -> Option<&str> {
    accounts
        .iter()
        .filter(|(id, account)| live(id) && account.v.is_some() && valid_account(id, account))
        .min_by(|(_, a), (_, b)| a.t.cmp(&b.t))
        .and_then(|(_, account)| account.v.as_deref())
}

impl Data {
    fn group_account(&self) -> Option<&str> {
        group_account(&self.accounts, |id| {
            self.records.get(id).is_some_and(Member::live)
        })
    }

    /// Removed devices do not count: a device that joined later never hears of their entries, so
    /// the summaries would differ for good.
    fn live_accounts(&self) -> Accounts {
        self.accounts
            .iter()
            .filter(|(id, _)| self.records.get(*id).is_some_and(Member::live))
            .map(|(id, account)| (id.clone(), account.clone()))
            .collect()
    }

    fn set_aside(&self, id: &str) -> bool {
        self.accounts
            .get(id)
            .and_then(|account| account.v.as_deref())
            .zip(self.group_account())
            .is_some_and(|(own, group)| own != group)
    }
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

impl Data {
    /// The latest time that counts. The own clock is part of it, so that a computer whose clock
    /// falls back does not lose the devices it knows.
    fn latest(&self, now: u64) -> u64 {
        now.saturating_add(MAX_FUTURE_MS).max(self.clock_ms)
    }

    /// Whether a removed device still knows the current key.
    fn awaits_key(&self) -> bool {
        self.hub
            .as_ref()
            .zip(self.retired.as_ref())
            .is_some_and(|(hub, retired)| hub.name <= retired.name)
    }

    fn retire_key(&mut self, since: u64) {
        let since = match &self.retired {
            Some(retired) if self.awaits_key() => retired.since.min(since),
            _ => since,
        };
        self.retired = self.hub.as_ref().map(|hub| RetiredKey {
            name: hub.name.clone(),
            since,
        });
    }

    #[cfg(feature = "shelf")]
    fn key_overdue(&self, now: u64) -> bool {
        self.awaits_key()
            && self
                .retired
                .as_ref()
                .is_some_and(|retired| now.abs_diff(retired.since) >= KEY_WAIT_MS)
    }

    /// Stored values that do not count are absent. What this computer signed while its own clock
    /// was ahead is signed again with the right time.
    fn settle(&mut self, key: &LocalKey, now: u64) -> Result<bool> {
        let latest = self.latest(now);
        let mut changed = false;
        if self
            .hub
            .as_ref()
            .is_some_and(|hub| !GroupKey::counts(&hub.name, latest))
        {
            self.hub = None;
            self.retired = None;
            changed = true;
        }
        let accounts: Vec<_> = self
            .accounts
            .iter()
            .filter(|(_, account)| account.t.clock() > latest)
            .map(|(id, _)| id.clone())
            .collect();
        for id in accounts {
            let account = self.accounts.remove(&id).unwrap();
            if id == key.id {
                let t = self.stamp(&key.id, now);
                self.accounts.insert(id, MemberAccount { v: account.v, t });
            }
            changed = true;
        }
        let ahead: Vec<_> = self
            .records
            .values()
            .filter(|member| member.ahead(latest))
            .cloned()
            .collect();
        for old in ahead {
            changed = true;
            let own = old.id == key.id;
            let ours = |proof: &Attestation| proof.by == key.id && proof.t.clock() > latest;
            let mut member = old.clone();
            member.forget_ahead(latest);
            let mut sign =
                old.profile.as_ref().is_some_and(ours) || own && member.profile.is_none();
            let readmit = if own {
                member.added.sig.is_empty()
            } else {
                old.admissions().any(ours)
            };
            if !old.live() && old.removed.as_ref().is_some_and(ours) {
                let t = self.stamp_after(&key.id, now, Some(member.membership_floor()));
                member.removed = Some(sign_removal(key, &member.id, t)?);
            } else if readmit && member.removed.is_none() {
                let t = self.stamp_after(&key.id, now, Some(member.membership_floor()));
                member.keep_grant(sign_admission(key, &member, t)?);
                sign |= own;
            }
            if member.added.sig.is_empty() && member.removed.is_none() {
                self.records.remove(&member.id);
                continue;
            }
            if sign {
                let floor = member.name.t.clone();
                set_profile(&mut member, &old);
                member.name.t = floor;
                sign_profile(self, key, now, &mut member)?;
            }
            self.records.insert(member.id.clone(), member);
        }
        if changed && self.records.contains_key(&key.id) {
            resign_orphans(self, key, now)?;
        }
        Ok(changed)
    }

    fn stamp(&mut self, id: &str, now: u64) -> Stamp {
        if now > self.clock_ms {
            self.clock_ms = now;
            self.clock_counter = 0;
        } else if let Some(counter) = self.clock_counter.checked_add(1) {
            self.clock_counter = counter;
        } else {
            self.clock_ms += 1;
            self.clock_counter = 0;
        }
        Stamp(format!(
            "{:012x}-{:04x}-{}",
            self.clock_ms,
            self.clock_counter,
            &id[..16]
        ))
    }

    fn observe(&mut self, stamp: &Stamp, now: u64) {
        let ms = stamp.clock();
        if ms > now.saturating_add(MAX_FUTURE_MS) {
            return;
        }
        let counter = stamp.counter();
        if (ms, counter) > (self.clock_ms, self.clock_counter) {
            self.clock_ms = ms;
            self.clock_counter = counter;
        }
    }

    /// The floor counts, so it is at most a day ahead and there is always a later stamp.
    fn stamp_after(&mut self, id: &str, now: u64, floor: Option<&Stamp>) -> Stamp {
        let local = self.stamp(id, now);
        let Some(floor) = floor
            .filter(|floor| (floor.clock(), floor.counter()) >= (local.clock(), local.counter()))
        else {
            return local;
        };
        let (counter, carry) = floor.counter().overflowing_add(1);
        let ms = floor.clock() + u64::from(carry);
        Stamp(format!("{ms:012x}-{counter:04x}-{}", &id[..16]))
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn can_rejoin(data: &Data, writer: &Member) -> bool {
    data.records
        .get(&writer.id)
        .filter(|known| !known.live())
        .and_then(|known| known.removed.as_ref())
        .is_some_and(|removal| {
            writer
                .admissions()
                .any(|grant| grant.t > removal.t && usable_grant(&data.records, writer, grant))
        })
}

#[cfg(test)]
fn authorize_add(records: &BTreeMap<String, Member>, offered: &Member) -> bool {
    offered.valid()
        && offered
            .admissions()
            .any(|grant| usable_grant(records, offered, grant))
}

fn usable_grant(records: &BTreeMap<String, Member>, offered: &Member, grant: &Attestation) -> bool {
    grant.by != offered.id
        && records
            .get(&grant.by)
            .is_some_and(|signer| signer.live() && offered.valid_grant(grant, signer))
}

/// Each pass can establish another accepted computer. The record order on the wire is irrelevant.
fn merge_records(data: &mut Data, batch: &[Member], now: u64) -> BTreeSet<String> {
    let batch = &*counting(batch, data.latest(now));
    let mut changed = BTreeSet::new();
    loop {
        let mut advanced = false;
        for member in batch.iter().filter(|member| member.valid()) {
            let previous = data.records.get(&member.id);
            if previous.is_none() && data.records.len() >= LIMIT {
                continue;
            }
            let grants: Vec<_> = member
                .admissions()
                .filter(|grant| {
                    !previous.is_some_and(|known| {
                        known
                            .admissions()
                            .any(|old| old.by == grant.by && old.t >= grant.t)
                    }) && usable_grant(&data.records, member, grant)
                })
                .cloned()
                .collect();
            for grant in grants {
                data.observe(&grant.t, now);
                if let Some(known) = data.records.get_mut(&member.id) {
                    known.keep_grant(grant);
                } else {
                    let mut accepted = member.clone();
                    accepted.added = grant;
                    accepted.grants.clear();
                    accepted.removed = None;
                    blank_profile(&mut accepted);
                    data.records.insert(accepted.id.clone(), accepted);
                }
                changed.insert(member.id.clone());
                advanced = true;
            }
        }
        if !advanced {
            break;
        }
    }
    // Apply profile and revocation independently of whether the grant above was newer.
    for member in batch.iter().filter(|member| member.valid()) {
        let Some(current) = data.records.get(&member.id) else {
            continue;
        };
        let removal = member.removed.as_ref().filter(|removal| {
            current.removed.as_ref().is_none_or(|old| old.t < removal.t)
                && data.records.get(&removal.by).is_some_and(|signer| {
                    signer.active_at(&removal.t) && member.signed_removal(removal, signer)
                })
        });
        let profile = member.profile.as_ref().filter(|profile| {
            current.profile.as_ref().is_none_or(|old| old.t < profile.t)
                && valid_profile(member, &data.records)
        });
        if let Some(removal) = removal {
            data.observe(&removal.t, now);
            let known = data.records.get_mut(&member.id).unwrap();
            let was_live = known.live();
            known.removed = Some(removal.clone());
            // Whoever removes another device makes the new key. A device that leaves does not.
            if was_live && !known.live() && removal.by != member.id {
                data.retire_key(now);
            }
            changed.insert(member.id.clone());
        }
        if let Some(profile) = profile {
            data.observe(&profile.t, now);
            set_profile(data.records.get_mut(&member.id).unwrap(), member);
            changed.insert(member.id.clone());
        }
    }
    changed
}

fn digest(records: &BTreeMap<String, Member>) -> String {
    let mut digest = Sha256::new();
    for (id, record) in records {
        // A profile that is newer than the removal does not reach every device.
        let newest = match &record.removed {
            Some(removal) if !record.live() => &removal.t,
            _ => record.newest(),
        };
        digest.update(format!("{id} {}\n", newest.0));
    }
    format!("{:x}", digest.finalize())
}

pub(crate) struct Members {
    path: PathBuf,
    pub(super) key: Arc<LocalKey>,
    data: Mutex<Data>,
    #[cfg(feature = "shelf")]
    shelf: std::sync::OnceLock<Arc<cloudwind_shelf_core::sqlite::SqliteStore>>,
    #[cfg(feature = "shelf")]
    revision: std::sync::atomic::AtomicU64,
}

impl Members {
    pub(super) fn open(
        dir: &Path,
        key: Arc<LocalKey>,
        name: String,
        os: String,
        addr: Vec<Ipv4Addr>,
        port: u16,
    ) -> Result<Self> {
        let path = dir.join("members.json");
        let data = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&Zeroizing::new(bytes))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Data::default(),
            Err(error) => return Err(error.into()),
        };
        let members = Self {
            path,
            key,
            data: Mutex::new(data),
            #[cfg(feature = "shelf")]
            shelf: Default::default(),
            #[cfg(feature = "shelf")]
            revision: Default::default(),
        };
        members.transaction(|next, key, now| {
            let settled = next.settle(key, now)?;
            if next.records.contains_key(&key.id) {
                return Ok(((), settled));
            }
            let own = grant(
                next,
                key,
                now,
                Kind::Computer,
                os,
                key.key.clone(),
                name,
                addr,
                port,
                None,
                None,
            )?;
            next.records.insert(key.id.clone(), own);
            Ok(((), true))
        })?;
        Ok(members)
    }

    fn transaction<T>(
        &self,
        change: impl FnOnce(&mut Data, &LocalKey, u64) -> Result<(T, bool)>,
    ) -> Result<T> {
        let mut current = self.data.lock().unwrap();
        let mut next = current.clone();
        let now = now_ms().saturating_add_signed(current.clock_offset);
        let (value, changed) = change(&mut next, &self.key, now)?;
        if changed {
            persist(&self.path, &next)?;
            *current = next;
            #[cfg(feature = "shelf")]
            self.revision
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(value)
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn now_ms(&self) -> u64 {
        now_ms().saturating_add_signed(self.data.lock().unwrap().clock_offset)
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn latest_ms(&self) -> u64 {
        let data = self.data.lock().unwrap();
        data.latest(now_ms().saturating_add_signed(data.clock_offset))
    }

    /// The hub told the time. Only this turns the own clock back.
    #[cfg(feature = "shelf")]
    pub(crate) fn set_clock_offset(&self, offset: i64) -> Result<()> {
        let mut current = self.data.lock().unwrap();
        let now = now_ms().saturating_add_signed(offset);
        let same = current.clock_offset == offset;
        let tolerance = if same { MAX_FUTURE_MS } else { 2_000 };
        let ahead = current.clock_ms > now.saturating_add(tolerance);
        if same && !ahead {
            return Ok(());
        }
        let mut next = current.clone();
        next.clock_offset = offset;
        if ahead {
            next.clock_ms = now;
            next.clock_counter = 0;
        }
        let settled = next.settle(&self.key, now)?;
        persist(&self.path, &next)?;
        *current = next;
        if settled {
            self.revision
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }

    /// Without the hub nothing notices any more that the clock has been set.
    #[cfg(feature = "shelf")]
    pub(crate) fn clear_clock_offset(&self) -> Result<()> {
        let mut current = self.data.lock().unwrap();
        if current.clock_offset == 0 {
            return Ok(());
        }
        let mut next = current.clone();
        next.clock_offset = 0;
        persist(&self.path, &next)?;
        *current = next;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<Member> {
        self.data.lock().unwrap().records.get(id).cloned()
    }

    pub fn live_kind(&self, id: &str) -> Option<Kind> {
        let data = self.data.lock().unwrap();
        let member = data.records.get(id)?;
        (member.live() && data.records[&self.key.id].live()).then_some(member.kind)
    }

    pub fn list(&self) -> Vec<Member> {
        self.data
            .lock()
            .unwrap()
            .records
            .values()
            .cloned()
            .collect()
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn enable_hub(&self, shelf: Arc<cloudwind_shelf_core::sqlite::SqliteStore>) {
        let _ = self.shelf.set(shelf);
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn ensure_hub(&self, rotate: bool) -> Result<()> {
        self.transaction(|data, key, now| {
            if !data.records.get(&key.id).is_some_and(Member::live)
                || data.set_aside(&key.id)
                || (!rotate
                    && !data.key_overdue(now)
                    && (data.hub.is_some()
                        || !data.records.values().any(|m| m.id != key.id && m.live())))
            {
                return Ok(((), false));
            }
            let Some(shelf) = self.shelf.get() else {
                return Ok(((), false));
            };
            let generation = data
                .hub
                .as_ref()
                .and_then(|hub| GroupKey::generation(&hub.name))
                .unwrap_or(0)
                .saturating_add(1);
            let hub = GroupKey::fresh(generation);
            ensure!(
                GroupKey::counts(&hub.name, data.latest(now)),
                "the next key does not count yet"
            );
            let raw = hub.open().expect("fresh key");
            let sealed = STANDARD.encode(shelf.seal_local_metadata(&*raw)?);
            data.hub = Some(SealedGroupKey {
                name: hub.name,
                sealed,
            });
            data.retired = None;
            Ok(((), true))
        })
    }

    /// Whether a removed device still knows the current key.
    pub(crate) fn awaits_key(&self) -> bool {
        self.data.lock().unwrap().awaits_key()
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn key_overdue(&self) -> bool {
        let data = self.data.lock().unwrap();
        data.key_overdue(now_ms().saturating_add_signed(data.clock_offset))
    }

    pub(crate) fn hub_name(&self) -> Option<String> {
        self.data
            .lock()
            .unwrap()
            .hub
            .as_ref()
            .map(|hub| hub.name.clone())
    }

    /// The key to hand to a device. One that a removed device still knows is not passed on.
    pub(crate) fn hub_for(&self, id: &str) -> Option<GroupKey> {
        if self.awaits_key() {
            return None;
        }
        self.current_hub(id)
    }

    /// The key this computer connects with.
    #[cfg(feature = "shelf")]
    pub(crate) fn own_hub(&self) -> Option<GroupKey> {
        self.current_hub(&self.key.id)
    }

    fn current_hub(&self, id: &str) -> Option<GroupKey> {
        #[cfg(feature = "shelf")]
        {
            let data = self.data.lock().unwrap();
            if !data.records.get(id).is_some_and(Member::live)
                || !data.records.get(&self.key.id).is_some_and(Member::live)
                || data.set_aside(&self.key.id)
                || data.set_aside(id)
            {
                return None;
            }
            let hub = data.hub.as_ref()?;
            let shelf = self.shelf.get()?;
            let raw = Zeroizing::new(
                shelf
                    .unseal_local_metadata(&STANDARD.decode(&hub.sealed).ok()?)
                    .ok()?,
            );
            Some(GroupKey {
                name: hub.name.clone(),
                key: Zeroizing::new(STANDARD.encode(&*raw)),
            })
        }
        #[cfg(not(feature = "shelf"))]
        {
            let _ = id;
            None
        }
    }

    pub(crate) fn accept_hub(&self, id: &str, hub: Option<GroupKey>) -> Result<bool> {
        #[cfg(feature = "shelf")]
        {
            let Some(hub) = hub else { return Ok(false) };
            self.transaction(|data, key, now| {
                if !GroupKey::counts(&hub.name, data.latest(now))
                    || !data.records.get(id).is_some_and(Member::live)
                    || !data.records.get(&key.id).is_some_and(Member::live)
                    || data.set_aside(&key.id)
                    || data.set_aside(id)
                    || data
                        .hub
                        .as_ref()
                        .is_some_and(|current| current.name >= hub.name)
                {
                    return Ok((false, false));
                }
                let (Some(shelf), Some(raw)) = (self.shelf.get(), hub.open()) else {
                    return Ok((false, false));
                };
                let sealed = STANDARD.encode(shelf.seal_local_metadata(&*raw)?);
                data.hub = Some(SealedGroupKey {
                    name: hub.name,
                    sealed,
                });
                data.retired = None;
                Ok((true, true))
            })
        }
        #[cfg(not(feature = "shelf"))]
        {
            let _ = (id, hub);
            Ok(false)
        }
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn hub_records(&self, full: bool) -> Vec<Member> {
        let data = self.data.lock().unwrap();
        data.records
            .values()
            .filter(|record| {
                record.id == self.key.id
                    || if record.live() {
                        !full
                            && (record.added.by == self.key.id
                                || record
                                    .profile
                                    .as_ref()
                                    .is_some_and(|proof| proof.by == self.key.id))
                    } else {
                        full || record
                            .removed
                            .as_ref()
                            .is_some_and(|proof| proof.by == self.key.id)
                    }
            })
            .map(|record| {
                let mut record = record.clone();
                if record.id != self.key.id
                    && record
                        .profile
                        .as_ref()
                        .is_some_and(|proof| proof.by != self.key.id)
                {
                    blank_profile(&mut record);
                }
                record
            })
            .collect()
    }

    pub(crate) fn accounts(&self) -> Accounts {
        self.data.lock().unwrap().live_accounts()
    }

    pub(crate) fn accounts_digest(&self) -> String {
        accounts_digest(&self.accounts())
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn own_account(&self) -> Option<String> {
        self.data
            .lock()
            .unwrap()
            .accounts
            .get(&self.key.id)
            .and_then(|account| account.v.clone())
    }

    pub(crate) fn group_account(&self) -> Option<String> {
        self.data.lock().unwrap().group_account().map(str::to_owned)
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn cloud_with(&self, id: &str) -> bool {
        let data = self.data.lock().unwrap();
        let signed_in = |id: &str| data.accounts.get(id).and_then(|account| account.v.as_ref());
        data.records.get(id).is_some_and(Member::live)
            && signed_in(id).is_some_and(|other| signed_in(&self.key.id) == Some(other))
            && !data.set_aside(&self.key.id)
            && !data.set_aside(id)
    }

    pub(crate) fn set_aside(&self, id: &str) -> bool {
        let data = self.data.lock().unwrap();
        data.set_aside(&self.key.id) || data.set_aside(id)
    }

    pub(crate) fn pairing_conflicts(
        &self,
        accounts: &Accounts,
        records: &[Member],
        joining: &str,
    ) -> bool {
        let incoming = group_account(accounts, |id| {
            id == joining || records.iter().any(|m| m.id == id && m.live())
        });
        incoming
            .zip(self.group_account().as_deref())
            .is_some_and(|(incoming, own)| incoming != own)
    }

    pub(crate) fn merge_accounts(&self, accounts: Accounts) -> Result<bool> {
        self.transaction(|data, key, now| {
            let latest = data.latest(now);
            let mut changed = false;
            for (id, incoming) in accounts {
                if id == key.id
                    || incoming.t.clock() > latest
                    || !data.records.get(&id).is_some_and(Member::live)
                    || !valid_account(&id, &incoming)
                    || data
                        .accounts
                        .get(&id)
                        .is_some_and(|old| old.t >= incoming.t)
                {
                    continue;
                }
                data.observe(&incoming.t, now);
                data.accounts.insert(id, incoming);
                changed = true;
            }
            Ok((changed, changed))
        })
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn set_account(&self, value: Option<String>) -> Result<bool> {
        self.transaction(|data, key, now| {
            if !data.records.get(&key.id).is_some_and(Member::live)
                || data
                    .accounts
                    .get(&key.id)
                    .and_then(|account| account.v.as_ref())
                    == value.as_ref()
            {
                return Ok((false, false));
            }
            let floor = data.accounts.get(&key.id).map(|account| account.t.clone());
            let t = data.stamp_after(&key.id, now, floor.as_ref());
            data.accounts
                .insert(key.id.clone(), MemberAccount { v: value, t });
            Ok((true, true))
        })
    }

    pub fn digest(&self) -> String {
        digest(&self.data.lock().unwrap().records)
    }

    pub fn own(&self) -> Member {
        self.get(&self.key.id).expect("local membership")
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn sign_text(&self, text: &str) -> Result<String> {
        self.key.sign(text.as_bytes())
    }

    pub fn has_live_phone(&self) -> bool {
        self.data
            .lock()
            .unwrap()
            .records
            .values()
            .any(|member| member.kind == Kind::Phone && member.live())
    }

    pub fn joined(&self) -> bool {
        self.data.lock().unwrap().records[&self.key.id].live()
    }

    pub fn update_local(&self, name: String, addrs: Vec<Ipv4Addr>, port: u16) -> Result<bool> {
        self.transaction(|data, key, now| {
            let mut own = data.records[&key.id].clone();
            if own.name.v == name && own.addrs == addrs && own.port == port {
                return Ok((false, false));
            }
            own.name.v = name;
            own.addrs = addrs;
            own.port = port;
            sign_profile(data, key, now, &mut own)?;
            data.records.insert(own.id.clone(), own);
            Ok((true, true))
        })
    }

    pub fn update_phone(
        &self,
        id: &str,
        name: Option<String>,
        push: Option<Option<PushRegistration>>,
    ) -> Result<bool> {
        self.transaction(|data, key, now| {
            let Some(mut phone) = data
                .records
                .get(id)
                .filter(|m| m.kind == Kind::Phone && m.live())
                .cloned()
            else {
                return Ok((false, false));
            };
            let name = name.unwrap_or_else(|| phone.name.v.clone());
            let push = push.unwrap_or_else(|| phone.push.clone());
            if phone.name.v == name && phone.push == push {
                return Ok((false, false));
            }
            phone.name.v = name;
            phone.push = push;
            sign_profile(data, key, now, &mut phone)?;
            data.records.insert(id.into(), phone);
            Ok((true, true))
        })
    }

    pub fn merge(&self, caller: &str, records: &[Member]) -> Result<BTreeSet<String>> {
        self.merge_from(caller, records, None)
    }

    fn merge_from(
        &self,
        caller: &str,
        records: &[Member],
        rejoining: Option<&Member>,
    ) -> Result<BTreeSet<String>> {
        self.transaction(|data, key, now| {
            if let Some(own) = rejoining {
                let own = counting(std::slice::from_ref(own), data.latest(now));
                if !can_rejoin(data, &own[0]) {
                    return Ok((BTreeSet::new(), false));
                }
            }
            ensure!(
                rejoining.is_some() || data.records.get(caller).is_some_and(Member::live),
                "unknown or removed member"
            );
            let mut changes = merge_records(data, records, now);
            if !changes.is_empty() {
                changes.extend(resign_orphans(data, key, now)?);
            }
            let changed = !changes.is_empty();
            Ok((changes, changed))
        })
    }

    pub fn accept_caller(&self, record: &Member) -> Result<Option<Member>> {
        self.transaction(|data, _, now| {
            if let Some(existing) = data.records.get(&record.id).filter(|member| member.live()) {
                return Ok((Some(existing.clone()), false));
            }
            let changed = merge_records(data, std::slice::from_ref(record), now);
            Ok((
                data.records
                    .get(&record.id)
                    .filter(|member| member.live())
                    .cloned(),
                !changed.is_empty(),
            ))
        })
    }

    pub fn join_computer(
        &self,
        remote: &Member,
        records: &[Member],
        address: Ipv4Addr,
        port: u16,
    ) -> Result<()> {
        ensure!(
            remote.kind == Kind::Computer && remote.valid(),
            "invalid computer identity"
        );
        self.transaction(|data, key, now| {
            // The pairing transcript authenticates both identities. An existing record for
            // the local member may have been removed before this new, explicitly approved join.
            restore_self(data, key, now)?;
            import_joined(data, key, now, records, &remote.id)?;
            let removal = counting(std::slice::from_ref(remote), data.latest(now))[0]
                .pairing_removal(&data.records);
            let admitted = grant(
                data,
                key,
                now,
                Kind::Computer,
                remote.os.clone(),
                remote.key.clone(),
                remote.name.v.clone(),
                if address.is_unspecified() {
                    remote.addrs.clone()
                } else {
                    vec![address]
                },
                port,
                None,
                removal,
            )?;
            data.records.insert(admitted.id.clone(), admitted);
            Ok(((), true))
        })
    }

    pub fn join_phone(
        &self,
        key: String,
        os: String,
        name: String,
        push: Option<PushRegistration>,
        records: &[Member],
        legacy_id: Option<&str>,
    ) -> Result<Member> {
        let id =
            key_id(Kind::Phone, &key).ok_or_else(|| anyhow::anyhow!("invalid phone public key"))?;
        ensure!(matches!(os.as_str(), "ios" | "android"), "invalid phone OS");
        self.transaction(|data, signer, now| {
            if let Some(legacy_id) = legacy_id {
                if let Some(existing) = data.upgrades.get(legacy_id) {
                    ensure!(existing == &id, "legacy device already upgraded");
                    let existing = data
                        .records
                        .get(existing)
                        .filter(|m| m.live())
                        .ok_or_else(|| anyhow::anyhow!("removed"))?;
                    return Ok((existing.clone(), false));
                }
                ensure!(data.records[&signer.id].live(), "removed");
                if let Some(existing) = data.records.get(&id) {
                    ensure!(existing.live(), "removed");
                    data.upgrades.insert(legacy_id.into(), id);
                    return Ok((existing.clone(), true));
                }
            }
            restore_self(data, signer, now)?;
            import_joined(data, signer, now, records, &id)?;
            let removal = legacy_id
                .is_none()
                .then(|| {
                    counting(records, data.latest(now))
                        .iter()
                        .filter(|member| {
                            member.id == id && member.kind == Kind::Phone && member.key == key
                        })
                        .filter_map(|member| member.pairing_removal(&data.records))
                        .max_by(|a, b| a.t.cmp(&b.t))
                })
                .flatten();
            let member = grant(
                data,
                signer,
                now,
                Kind::Phone,
                os,
                key,
                name,
                Vec::new(),
                0,
                push,
                removal,
            )?;
            data.records.insert(id.clone(), member.clone());
            if let Some(legacy_id) = legacy_id {
                data.upgrades.insert(legacy_id.into(), id);
            }
            Ok((member, true))
        })
    }

    pub fn upgrade(&self, legacy_id: &str) -> Option<String> {
        self.data.lock().unwrap().upgrades.get(legacy_id).cloned()
    }

    pub fn legacy_id(&self, id: &str) -> Option<String> {
        self.data
            .lock()
            .unwrap()
            .upgrades
            .iter()
            .find(|(_, upgraded)| upgraded.as_str() == id)
            .map(|(legacy, _)| legacy.clone())
    }

    pub fn remove(&self, id: &str) -> Result<bool> {
        self.transaction(|data, key, now| {
            let Some(mut removed) = data.records.get(id).filter(|m| m.live()).cloned() else {
                return Ok((false, false));
            };
            let t = data.stamp_after(&key.id, now, Some(removed.membership_floor()));
            removed.removed = Some(sign_removal(key, id, t)?);
            data.records.insert(id.into(), removed);
            if id != key.id {
                data.retire_key(0);
            }
            resign_orphans(data, key, now)?;
            Ok((true, true))
        })
    }

    /// The signed removal of a device, with its signer's admission in case the device never heard
    /// of the signer. Empty while the device is live or unknown.
    pub fn removal(&self, id: &str) -> Vec<Member> {
        let data = self.data.lock().unwrap();
        let Some(member) = data.records.get(id).filter(|member| !member.live()) else {
            return Vec::new();
        };
        let signer = member
            .removed
            .as_ref()
            .filter(|removal| removal.by != id)
            .and_then(|removal| data.records.get(&removal.by))
            .cloned()
            .map(|mut signer| {
                blank_profile(&mut signer);
                signer
            });
        signer.into_iter().chain([member.clone()]).collect()
    }

    pub fn clear_departed(&self) -> Result<()> {
        self.transaction(|data, key, _| {
            data.records.retain(|id, _| id == &key.id);
            data.upgrades.clear();
            data.accounts.clear();
            data.hub = None;
            data.retired = None;
            Ok(((), true))
        })
    }
}

fn persist(path: &Path, data: &Data) -> Result<()> {
    let dir = path.parent().expect("membership store parent");
    fs::create_dir_all(dir)?;
    let temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(temp.as_file(), data)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn restore_self(data: &mut Data, key: &LocalKey, now: u64) -> Result<()> {
    let mut own = data.records[&key.id].clone();
    if !own.live() {
        let t = data.stamp_after(&key.id, now, Some(own.membership_floor()));
        own.keep_grant(sign_admission(key, &own, t)?);
        data.records.insert(key.id.clone(), own);
    }
    Ok(())
}

fn sign_admission(key: &LocalKey, member: &Member, t: Stamp) -> Result<Attestation> {
    let sig = key.sign(addition_input(&member.id, member.kind, &t).as_bytes())?;
    Ok(Attestation {
        by: key.id.clone(),
        t,
        sig,
    })
}

fn sign_removal(key: &LocalKey, id: &str, t: Stamp) -> Result<Attestation> {
    let sig = key.sign(removal_input(id, &t).as_bytes())?;
    Ok(Attestation {
        by: key.id.clone(),
        t,
        sig,
    })
}

/// Later than the values it replaces, also when the clock was set back in the meantime.
fn sign_profile(data: &mut Data, key: &LocalKey, now: u64, member: &mut Member) -> Result<()> {
    let t = data.stamp_after(&key.id, now, Some(&member.name.t));
    member.name.t = t.clone();
    let sig = key.sign(&profile_input(member, &t))?;
    member.profile = Some(Attestation {
        by: key.id.clone(),
        t,
        sig,
    });
    Ok(())
}

fn grant(
    data: &mut Data,
    signer: &LocalKey,
    now: u64,
    kind: Kind,
    os: String,
    key: String,
    name: String,
    addrs: Vec<Ipv4Addr>,
    port: u16,
    push: Option<PushRegistration>,
    offered_removal: Option<Attestation>,
) -> Result<Member> {
    let id = key_id(kind, &key).ok_or_else(|| anyhow::anyhow!("invalid member key"))?;
    ensure!(
        data.records.len() < LIMIT || data.records.contains_key(&id),
        "device group is full"
    );
    let previous = data.records.get(&id);
    let removed = previous
        .and_then(|current| current.removed.clone())
        .into_iter()
        .chain(offered_removal)
        .max_by(|a, b| a.t.cmp(&b.t));
    let grants = previous
        .map(|previous| previous.admissions().cloned().collect())
        .unwrap_or_default();
    let floor = previous
        .map(Member::membership_floor)
        .into_iter()
        .chain(removed.iter().map(|removal| &removal.t))
        .max()
        .cloned();
    let named = previous.map_or_else(|| Stamp(String::new()), |known| known.name.t.clone());
    let t = data.stamp_after(&signer.id, now, floor.as_ref());
    let mut member = Member {
        id,
        kind,
        os,
        key,
        name: Name {
            v: clean_device_name(&name).unwrap_or_else(|| "Device".into()),
            t: named,
        },
        addrs,
        port,
        push,
        added: Attestation {
            by: String::new(),
            t: Stamp(String::new()),
            sig: String::new(),
        },
        removed,
        profile: None,
        grants,
    };
    member.keep_grant(sign_admission(signer, &member, t)?);
    sign_profile(data, signer, now, &mut member)?;
    Ok(member)
}

fn importable(
    member: &Member,
    offered: &BTreeMap<String, Member>,
    local: &BTreeMap<String, Member>,
) -> bool {
    member.valid()
        && member.live()
        && member.signed_by(
            offered
                .get(&member.added.by)
                .or_else(|| local.get(&member.added.by))
                .unwrap_or(member),
        )
        && !local.get(&member.id).is_some_and(|known| !known.live())
}

fn import_joined(
    data: &mut Data,
    key: &LocalKey,
    now: u64,
    records: &[Member],
    joining: &str,
) -> Result<()> {
    ensure!(records.len() <= LIMIT, "device group is full");
    let offered: BTreeMap<_, _> = counting(records, data.latest(now))
        .iter()
        .filter(|member| member.valid())
        .map(|member| (member.id.clone(), member.clone()))
        .collect();
    for member in offered.values() {
        if member.id == joining
            || member.id == key.id
            || !importable(member, &offered, &data.records)
        {
            continue;
        }
        if data
            .records
            .get(&member.id)
            .is_some_and(|local| local.added.t >= member.added.t)
        {
            continue;
        }
        data.observe(&member.added.t, now);
        let profile_valid = valid_profile(member, &offered) || valid_profile(member, &data.records);
        let previous = data.records.get(&member.id);
        ensure!(
            data.records.len() < LIMIT || previous.is_some(),
            "device group is full"
        );
        let mut accepted = member.clone();
        accepted.added = sign_admission(key, member, member.added.t.clone())?;
        accepted.grants.clear();
        accepted.removed = previous.and_then(|local| local.removed.clone());
        if let Some(local) = previous {
            for older in local.admissions() {
                accepted.keep_grant(older.clone());
            }
        }
        if !profile_valid {
            blank_profile(&mut accepted);
        }
        sign_profile(data, key, now, &mut accepted)?;
        data.records.insert(accepted.id.clone(), accepted);
    }
    Ok(())
}

fn resign_orphans(data: &mut Data, key: &LocalKey, now: u64) -> Result<BTreeSet<String>> {
    if !data.records[&key.id].live() {
        return Ok(BTreeSet::new());
    }
    let orphans: Vec<_> = data
        .records
        .values()
        .filter(|record| {
            record.live()
                && data
                    .records
                    .get(&record.added.by)
                    .is_some_and(|adder| !adder.live())
        })
        .cloned()
        .collect();
    let mut changed = BTreeSet::new();
    for mut record in orphans {
        if let Some((index, _)) = record
            .grants
            .iter()
            .enumerate()
            .filter(|(_, grant)| {
                grant.t == record.added.t && data.records.get(&grant.by).is_some_and(Member::live)
            })
            .max_by_key(|(_, grant)| &grant.by)
        {
            std::mem::swap(&mut record.added, &mut record.grants[index]);
        } else {
            let approval = sign_admission(key, &record, record.added.t.clone())?;
            let previous = std::mem::replace(&mut record.added, approval);
            record.grants.retain(|grant| grant.by != key.id);
            record.grants.push(previous);
        }
        record.grants.sort_by(|a, b| a.by.cmp(&b.by));
        // If the removed computer supplied the profile, retain that authenticated snapshot.
        if record
            .profile
            .as_ref()
            .is_some_and(|profile| data.records.get(&profile.by).is_some_and(|by| !by.live()))
        {
            sign_profile(data, key, now, &mut record)?;
        }
        changed.insert(record.id.clone());
        data.records.insert(record.id.clone(), record);
    }
    Ok(changed)
}

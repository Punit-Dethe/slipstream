use super::*;
use serde::de::{SeqAccess, Visitor};

const MONTH_MS: u64 = 30 * 24 * 60 * 60 * 1_000;
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReaderCase {
    Merge,
    Offer,
    Ignore,
}

fn fresh_request(known: Option<&Member>, since: u64) -> bool {
    match known {
        None => true,
        Some(known) => !known.live() && known.removed.as_ref().is_some_and(|r| since > r.t.clock()),
    }
}

pub(super) fn begin_cloud_join(data: &mut Data, writer: &Member, since: u64) -> Result<()> {
    ensure!(
        fresh_request(data.records.get(&writer.id), since),
        "This device can no longer be added."
    );
    data.cloud_waiting.insert(writer.id.clone());
    Ok(())
}

/// Bound the sequence before deserializing a 129th record.
pub(crate) fn read_members(raw: &serde_json::value::RawValue) -> serde_json::Result<Vec<Member>> {
    struct List;
    impl<'de> Visitor<'de> for List {
        type Value = Vec<Member>;

        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(out, "at most {LIMIT} device records")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut records = Vec::new();
            while records.len() < LIMIT {
                match seq.next_element()? {
                    Some(record) => records.push(record),
                    None => return Ok(records),
                }
            }
            if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::invalid_length(LIMIT + 1, &self));
            }
            Ok(records)
        }
    }
    let mut decoder = serde_json::Deserializer::from_str(raw.get());
    serde::de::Deserializer::deserialize_seq(&mut decoder, List)
}

pub(crate) fn valid_introduction(writer: &Member, records: &BTreeMap<String, Member>) -> bool {
    if !writer.valid() {
        return false;
    }
    if !writer.live()
        && writer.removed.as_ref().is_some_and(|removal| {
            removal.by == writer.id && writer.signed_removal(removal, writer)
        })
    {
        // A device that leaves may have cleared the computers that signed its profile.
        return true;
    }
    (writer.admissions().any(|grant| {
        records
            .get(&grant.by)
            .is_some_and(|signer| signer.valid() && writer.valid_grant(grant, signer))
    }) || (writer.kind == Kind::Phone
        && writer.added.by == writer.id
        && writer.added.t.valid(&writer.id)
        && writer.verify(
            addition_input(&writer.id, writer.kind, &writer.added.t).as_bytes(),
            &writer.added.sig,
        )))
        && valid_profile(writer, records)
}

impl Members {
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn awaiting_confirmation(&self, id: &str) -> bool {
        self.data.lock().unwrap().cloud_waiting.contains(id)
    }

    pub(crate) fn state_dir(&self) -> &Path {
        self.path.parent().expect("membership store parent")
    }

    pub(crate) fn id(&self) -> &str {
        &self.key.id
    }

    pub(crate) fn sign_introduction(&self, bytes: &[u8]) -> Result<String> {
        self.key.sign(bytes)
    }

    pub(crate) fn cloud_sign_in(&self) -> Result<()> {
        self.transaction(|data, key, now| {
            let departed = !data.records[&key.id].live();
            if departed {
                restore_self(data, key, now)?;
                let mut own = data.records[&key.id].clone();
                sign_profile(data, key, now, &mut own)?;
                data.records.insert(key.id.clone(), own);
            }
            Ok(((), departed))
        })
    }

    pub(crate) fn reader_case(&self, writer: &Member, since: u64, at: u64, now: u64) -> ReaderCase {
        reader_case(&self.data.lock().unwrap(), writer, since, at, now)
    }
}

fn reader_case(data: &Data, writer: &Member, since: u64, at: u64, now: u64) -> ReaderCase {
    let known = data.records.get(&writer.id);
    if known.is_some_and(Member::live) || can_rejoin(data, writer) {
        return ReaderCase::Merge;
    }
    if !writer.live()
        || !fresh_request(known, since)
        || at < now.saturating_sub(MONTH_MS)
        || data
            .cloud_decisions
            .get(&writer.id)
            .is_some_and(|&(dismissed, until)| dismissed >= since && now < until)
    {
        ReaderCase::Ignore
    } else {
        ReaderCase::Offer
    }
}

#[cfg(test)]
pub(crate) fn fixture_case(
    records: Vec<Member>,
    writer: &Member,
    since: u64,
    at: u64,
    now: u64,
) -> &'static str {
    let data = Data {
        records: records
            .into_iter()
            .map(|member| (member.id.clone(), member))
            .collect(),
        ..Data::default()
    };
    match reader_case(&data, writer, since, at, now) {
        ReaderCase::Merge => "merge",
        ReaderCase::Offer => "offer",
        ReaderCase::Ignore => "ignore",
    }
}

impl Members {
    pub(crate) fn cloud_review_at(&self, id: &str, at: u64, now: u64) -> u64 {
        let data = self.data.lock().unwrap();
        let expiry = at.saturating_add(MONTH_MS + 1);
        let decision = data
            .cloud_decisions
            .get(id)
            .map_or(u64::MAX, |choice| choice.1);
        [expiry, decision]
            .into_iter()
            .filter(|&time| time > now)
            .min()
            .unwrap_or(u64::MAX)
    }

    pub(crate) fn merge_cloud(&self, writer: &Member, records: &[Member]) -> Result<bool> {
        if self.live_kind(&writer.id).is_some() {
            return self.merge(&writer.id, records).map(|ids| !ids.is_empty());
        }
        self.merge_from(&writer.id, records, Some(writer))
            .map(|ids| !ids.is_empty())
    }

    pub(crate) fn join_cloud(&self, writer: &Member, records: &[Member], since: u64) -> Result<()> {
        match writer.kind {
            Kind::Computer => self.join_computer_at(
                writer,
                records,
                writer.addrs.clone(),
                writer.port,
                Some(since),
            ),
            Kind::Phone => self
                .join_phone_at(
                    writer.key.clone(),
                    writer.os.clone(),
                    writer.name.v.clone(),
                    writer.push.clone(),
                    records,
                    None,
                    Some((writer, since)),
                )
                .map(drop),
        }
    }

    pub(crate) fn dismiss_cloud(&self, id: &str, since: u64, ignore: bool, now: u64) -> Result<()> {
        self.transaction(|data, _, _| {
            data.cloud_decisions
                .retain(|_, &mut (_, until)| until > now);
            if !data.cloud_decisions.contains_key(id) && data.cloud_decisions.len() >= LIMIT {
                if let Some(oldest) = data
                    .cloud_decisions
                    .iter()
                    .min_by_key(|(_, (since, _))| *since)
                    .map(|(id, _)| id.clone())
                {
                    data.cloud_decisions.remove(&oldest);
                }
            }
            let until = if ignore {
                u64::MAX
            } else {
                now.saturating_add(DAY_MS)
            };
            data.cloud_decisions.insert(id.into(), (since, until));
            Ok(((), true))
        })
    }

    pub(crate) fn cloud_waiting(&self) -> Vec<Member> {
        let data = self.data.lock().unwrap();
        data.cloud_waiting
            .iter()
            .filter_map(|id| data.records.get(id).filter(|member| member.live()).cloned())
            .collect()
    }

    pub(crate) fn cloud_confirmed(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.transaction(|data, _, _| {
            let old = data.cloud_waiting.len();
            for id in ids {
                data.cloud_waiting.remove(id);
            }
            Ok(((), old != data.cloud_waiting.len()))
        })
    }

    pub(crate) fn cloud_brings(
        &self,
        writer: &str,
        offered: &BTreeMap<String, Member>,
    ) -> Vec<String> {
        let data = self.data.lock().unwrap();
        offered
            .values()
            .filter(|member| {
                member.id != writer
                    && member.id != self.key.id
                    && !data.records.contains_key(&member.id)
                    && importable(member, offered, &data.records)
            })
            .map(|member| {
                if valid_profile(member, offered) || valid_profile(member, &data.records) {
                    clean_device_name(&member.name.v).unwrap_or_else(|| "Device".into())
                } else {
                    "Device".into()
                }
            })
            .collect()
    }
}

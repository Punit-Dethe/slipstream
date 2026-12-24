use super::*;
use serde::de::{SeqAccess, Visitor};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReaderCase {
    Merge,
    Join,
    Ignore,
}

/// The sign-in is the moment a device joined, so it competes with removals on one timeline.
fn signed_in_since_removal(known: Option<&Member>, writer: &Member, since: u64) -> bool {
    [known, Some(writer)]
        .into_iter()
        .flatten()
        .filter_map(|member| member.removed.as_ref())
        .all(|removal| since > removal.t.clock())
}

/// Every computer that admits this sign-in uses the same stamp, however late it hears about it.
fn sign_in_stamp(id: &str, since: u64) -> Stamp {
    Stamp(format!("{since:012x}-0000-{}", &id[..16]))
}

fn admit(
    data: &mut Data,
    key: &LocalKey,
    now: u64,
    writer: &Member,
    records: &[Member],
    since: u64,
) -> Result<()> {
    let writer = &counting(std::slice::from_ref(writer), data.latest(now))[0];
    ensure!(
        reader_case(data, writer, since) == ReaderCase::Join,
        "This sign-in is no longer current."
    );
    import_joined(data, key, now, records, &writer.id)?;
    ensure!(
        data.records.len() < LIMIT || data.records.contains_key(&writer.id),
        "device group is full"
    );
    let t = sign_in_stamp(&writer.id, since);
    ensure!(t.valid_version(), "invalid sign-in time");
    data.observe(&t, now);
    let mut member = data.records.get(&writer.id).cloned().unwrap_or_else(|| {
        let mut member = writer.clone();
        member.added = Attestation {
            by: String::new(),
            t: Stamp(String::new()),
            sig: String::new(),
        };
        member.removed = writer.pairing_removal(&data.records);
        member.profile = None;
        member.grants.clear();
        member
    });
    member.keep_grant(sign_admission(key, writer, t)?);
    let newer = writer.profile.as_ref().map(|profile| &profile.t)
        > member.profile.as_ref().map(|profile| &profile.t);
    if newer {
        set_profile(&mut member, writer);
        // Its own signature needs no replacement, so computers do not take turns signing it.
        if !valid_profile(writer, &data.records) {
            sign_profile(data, key, now, &mut member)?;
        }
    }
    data.records.insert(member.id.clone(), member);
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

    pub(crate) fn state_dir(&self) -> &Path {
        self.path.parent().expect("membership store parent")
    }

    pub(crate) fn id(&self) -> &str {
        &self.key.id
    }

    pub(crate) fn sign_introduction(&self, bytes: &[u8]) -> Result<String> {
        self.key.sign(bytes)
    }

    /// Returns the time of the sign-in, which is later than any removal of this device.
    pub(crate) fn cloud_sign_in(&self, now: u64) -> Result<u64> {
        self.transaction(|data, key, clock| {
            let mut own = data.records[&key.id].clone();
            let since = own
                .removed
                .as_ref()
                .map_or(now, |removal| now.max(removal.t.clock() + 1));
            // Also covers a removal that this device has not heard about yet.
            let t = sign_in_stamp(&key.id, since);
            data.observe(&t, clock);
            own.keep_grant(sign_admission(key, &own, t)?);
            // Devices that already know this one take the newer profile, not the admission.
            sign_profile(data, key, clock, &mut own)?;
            data.records.insert(key.id.clone(), own);
            Ok((since, true))
        })
    }

    pub(crate) fn reader_case(&self, writer: &Member, since: u64) -> ReaderCase {
        let data = self.data.lock().unwrap();
        let latest = data.latest(now_ms().saturating_add_signed(data.clock_offset));
        let writer = &counting(std::slice::from_ref(writer), latest)[0];
        match reader_case(&data, writer, since) {
            ReaderCase::Join if !data.records[&self.key.id].live() => ReaderCase::Ignore,
            case => case,
        }
    }

    pub(crate) fn live_ids(&self) -> BTreeSet<String> {
        let data = self.data.lock().unwrap();
        data.records
            .values()
            .filter(|member| member.live())
            .map(|member| member.id.clone())
            .collect()
    }
}

fn reader_case(data: &Data, writer: &Member, since: u64) -> ReaderCase {
    let known = data.records.get(&writer.id);
    if known.is_some_and(Member::live) || can_rejoin(data, writer) {
        ReaderCase::Merge
    } else if writer.live() && signed_in_since_removal(known, writer, since) {
        ReaderCase::Join
    } else {
        ReaderCase::Ignore
    }
}

#[cfg(test)]
pub(crate) fn fixture_case(records: Vec<Member>, writer: &Member, since: u64) -> &'static str {
    let data = Data {
        records: records
            .into_iter()
            .map(|member| (member.id.clone(), member))
            .collect(),
        ..Data::default()
    };
    match reader_case(&data, writer, since) {
        ReaderCase::Merge => "merge",
        ReaderCase::Join => "join",
        ReaderCase::Ignore => "ignore",
    }
}

impl Members {
    pub(crate) fn merge_cloud(&self, writer: &Member, records: &[Member]) -> Result<bool> {
        if self.live_kind(&writer.id).is_some() {
            return self.merge(&writer.id, records).map(|ids| !ids.is_empty());
        }
        self.merge_from(&writer.id, records, Some(writer))
            .map(|ids| !ids.is_empty())
    }

    /// Signing in to the same account makes the writer one of your devices.
    pub(crate) fn join_cloud(&self, writer: &Member, records: &[Member], since: u64) -> Result<()> {
        self.transaction(|data, key, now| {
            admit(data, key, now, writer, records, since)?;
            Ok(((), true))
        })
    }
}

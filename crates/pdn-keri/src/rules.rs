//! The rules over an establishment event that read no receipt, each with a refusal of its own.
//! Spec: `pdn-keri/validation`.

use alloc::borrow::ToOwned;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;

use kerita::event::{Event, Seal};
use kerita::primitive::{Primitive, Refusal};
use kerita::threshold::{Threshold, Weight};

use crate::roles::{ML_DSA_65, RecordKey, Role, RoleStatement};
use crate::state::IdentityState;

/// The bytes a KEL's events and role statements sum to at most: a starting value, not a measured
/// one (ADR-0017 DR-13).
pub const SIZE_LIMIT: usize = 67_108_864;
/// The devices a role statement lists at most (ADR-0017 DR-6).
pub const DEVICES: usize = 32;
const WITNESSES: usize = 3;
/// The code of a witness's AID: its ML-DSA-65 key, non-transferable.
const WITNESS: &str = "2AAD";
const ESTABLISHMENT_ONLY: &str = "EO";

/// The rule an establishment event is refused under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Rule {
    #[error("a delegated event")]
    Delegated,
    #[error("an inception whose traits are other than the establishment-only one, once")]
    Traits,
    #[error("an inception whose AID is not its SAID")]
    NotSelfAddressing,
    #[error("an inception with other than one current key at weight 1")]
    InceptionKeys,
    #[error("a seal beside the role statement's, or none")]
    Seal,
    #[error("a digest seal that holds another digest than the role statement's SAID")]
    Statement,
    #[error("a role statement of another number of entries than the event has next keys")]
    Entries,
    #[error("a next-key digest listed twice")]
    NextKeyTwice,
    #[error("a threshold that is no single clause of fractional weights")]
    Threshold,
    #[error("a weight other than its role's")]
    Weight,
    #[error("more than one external co-signer")]
    CoSigners,
    #[error("a current key listed twice")]
    KeyTwice,
    #[error("a current key under no commitment of the previous event")]
    Uncommitted,
    #[error("a current key at another weight than its commitment's")]
    CurrentWeight,
    #[error("a role changed")]
    RoleChanged,
    #[error("more than 32 devices")]
    Devices,
    #[error("a record key listed twice")]
    RecordKeyTwice,
    #[error("a record key that a rotation dropped")]
    RecordKeyDropped,
    #[error("another next key for a device that stays and does not sign")]
    Recommitted,
    #[error("a current key of another type than ML-DSA-65")]
    KeyType,
    #[error("fewer than 3 witnesses")]
    Witnesses,
    #[error("an even number of witnesses")]
    EvenWitnesses,
    #[error("a witness threshold other than a majority")]
    WitnessThreshold,
    #[error("a witness under another code than a non-transferable ML-DSA-65 key's")]
    WitnessKeyType,
    #[error("over the size limit")]
    Size,
}

/// What the rules read before any signature is verified.
pub(crate) struct Subject<'a> {
    pub previous: Option<&'a IdentityState>,
    pub event: &'a Event,
    pub roles: &'a RoleStatement,
}

/// What an event that passes leaves for the next one; `dropped` holds its own drops alone.
pub(crate) struct Passed {
    pub dropped: BTreeSet<RecordKey>,
    pub size: usize,
}

/// Every rule but [`signers`], which reads the signatures: a caller asks this one first, since
/// it costs no verification.
pub(crate) fn check(subject: &Subject<'_>) -> Result<Passed, Rule> {
    shape(subject)?;
    key_types(subject.event)?;
    statement(subject.event, subject.roles)?;
    next_keys(subject.event)?;
    weights(subject.event, subject.roles)?;
    current_keys(subject.event)?;
    committed(subject)?;
    carried(subject)?;
    let dropped = devices(subject.previous, subject.roles)?;
    commitments(subject)?;
    let previous = subject
        .previous
        .map_or(&[][..], |p| p.key_state().witnesses());
    let list = witness_list(previous, subject.event);
    witnesses(&list, subject.event.witness_threshold())?;
    let size = subject
        .previous
        .map_or(0, IdentityState::size)
        .saturating_add(subject.event.text().len())
        .saturating_add(subject.roles.text().len());
    if size > SIZE_LIMIT {
        return Err(Rule::Size);
    }
    Ok(Passed { dropped, size })
}

/// The witness list an event sets: an inception's own, a rotation's prior list without its cuts
/// and with its adds.
pub(crate) fn witness_list(previous: &[Primitive], event: &Event) -> Vec<Primitive> {
    if event.ilk().is_inception() {
        return event.witnesses().to_vec();
    }
    listed(previous, event.cuts(), event.adds())
}

/// `previous` without `cuts` and with `adds`.
pub(crate) fn listed(
    previous: &[Primitive],
    cuts: &[Primitive],
    adds: &[Primitive],
) -> Vec<Primitive> {
    let cut: BTreeSet<&str> = cuts.iter().map(Primitive::to_text).collect();
    previous
        .iter()
        .filter(|w| !cut.contains(w.to_text()))
        .chain(adds)
        .cloned()
        .collect()
}

/// The code of the digest a next key is committed by.
pub(crate) const DIGEST: &str = "E";

/// The digest a next key is committed by: Blake3-256 over the key's text.
pub(crate) fn commitment(key: &Primitive) -> Result<Primitive, Refusal> {
    Primitive::new(DIGEST, blake3::hash(key.to_text().as_bytes()).as_bytes())
}

/// The weights of a threshold that is one clause of fractional weights.
pub(crate) fn clause(threshold: Option<&Threshold>) -> Result<&[Weight], Rule> {
    match threshold {
        Some(Threshold::Weighted(clauses)) => match clauses.as_slice() {
            [one] => Ok(one),
            _ => Err(Rule::Threshold),
        },
        _ => Err(Rule::Threshold),
    }
}

/// The weight a role's key carries in a statement of `devices` devices and `co_signers` external
/// co-signers, as numerator and denominator.
pub(crate) fn weight_of(role: &Role, devices: usize, co_signers: usize) -> (u64, u64) {
    let sole = devices == 1 && co_signers == 0;
    match role {
        Role::Recovery(_) => (1, 1),
        Role::Device(_) if sole => (1, 1),
        Role::Device(_) | Role::CoSigner => (1, 2),
    }
}

fn is(weight: Weight, (numerator, denominator): (u64, u64)) -> bool {
    weight.numerator() == numerator && weight.denominator() == denominator
}

fn shape(subject: &Subject<'_>) -> Result<(), Rule> {
    let event = subject.event;
    if event.ilk().is_delegated() || event.delegator().is_some() {
        return Err(Rule::Delegated);
    }
    if subject.previous.is_some() {
        return Ok(());
    }
    // Alone: `kerita`, as keripy, takes it any number of times.
    if event.traits() != [ESTABLISHMENT_ONLY] {
        return Err(Rule::Traits);
    }
    if event.prefix() != event.said() {
        return Err(Rule::NotSelfAddressing);
    }
    match (event.keys(), clause(event.key_threshold())?) {
        ([_], [weight]) if is(*weight, (1, 1)) => Ok(()),
        _ => Err(Rule::InceptionKeys),
    }
}

/// Every current key is an ML-DSA-65 key, whatever role its commitment has.
fn key_types(event: &Event) -> Result<(), Rule> {
    if event.keys().iter().all(|k| k.code() == ML_DSA_65) {
        Ok(())
    } else {
        Err(Rule::KeyType)
    }
}

fn statement(event: &Event, roles: &RoleStatement) -> Result<(), Rule> {
    match event.seals() {
        [Seal::Digest(digest)] if digest == roles.said() => {}
        [Seal::Digest(_)] => return Err(Rule::Statement),
        _ => return Err(Rule::Seal),
    }
    if roles.roles().len() == event.next_digests().len() {
        Ok(())
    } else {
        Err(Rule::Entries)
    }
}

/// One key under 2 digests would sign at both and alone carry the weight of 2 parties.
fn next_keys(event: &Event) -> Result<(), Rule> {
    if twice(event.next_digests()) {
        Err(Rule::NextKeyTwice)
    } else {
        Ok(())
    }
}

/// A copy of a key adds no weight, and a signature to verify.
fn current_keys(event: &Event) -> Result<(), Rule> {
    if twice(event.keys()) {
        Err(Rule::KeyTwice)
    } else {
        Ok(())
    }
}

/// Whether `items` holds one primitive twice.
pub(crate) fn twice(items: &[Primitive]) -> bool {
    let distinct: BTreeSet<&str> = items.iter().map(Primitive::to_text).collect();
    distinct.len() != items.len()
}

fn weights(event: &Event, roles: &RoleStatement) -> Result<(), Rule> {
    clause(event.key_threshold())?;
    let next = clause(event.next_threshold())?;
    let count = |wanted: fn(&Role) -> bool| roles.roles().iter().filter(|r| wanted(r)).count();
    let devices = count(|r| matches!(r, Role::Device(_)));
    let co_signers = count(|r| matches!(r, Role::CoSigner));
    if co_signers > 1 {
        return Err(Rule::CoSigners);
    }
    let fits = roles.roles().len() == next.len()
        && roles
            .roles()
            .iter()
            .zip(next)
            .all(|(role, weight)| is(*weight, weight_of(role, devices, co_signers)));
    if fits { Ok(()) } else { Err(Rule::Weight) }
}

/// Every current key of a rotation is under a commitment of the previous event.
fn committed(subject: &Subject<'_>) -> Result<(), Rule> {
    let Some(previous) = subject.previous else {
        return Ok(());
    };
    let next: BTreeSet<&str> = previous
        .key_state()
        .next_digests()
        .iter()
        .map(Primitive::to_text)
        .collect();
    let held = subject
        .event
        .keys()
        .iter()
        .all(|key| commitment(key).is_ok_and(|digest| next.contains(digest.to_text())));
    if held { Ok(()) } else { Err(Rule::Uncommitted) }
}

/// Each current key of a rotation carries the weight the previous event committed at the digest
/// its signature exposes; `exposed` holds, for each key, the slot of that digest.
pub(crate) fn signers(
    previous: &IdentityState,
    event: &Event,
    exposed: &[(usize, usize)],
) -> Result<(), Rule> {
    let current = clause(event.key_threshold())?;
    let committed = clause(Some(previous.key_state().next_threshold()))?;
    exposed.iter().try_for_each(
        |&(index, slot)| match (current.get(index), committed.get(slot)) {
            (Some(now), Some(was)) if now == was => Ok(()),
            _ => Err(Rule::CurrentWeight),
        },
    )
}

/// A next-key digest the previous event also holds keeps the role it had there.
fn carried(subject: &Subject<'_>) -> Result<(), Rule> {
    let Some(previous) = subject.previous else {
        return Ok(());
    };
    let before: BTreeMap<&str, &Role> = previous
        .key_state()
        .next_digests()
        .iter()
        .map(Primitive::to_text)
        .zip(previous.roles().roles())
        .collect();
    let kept = subject
        .event
        .next_digests()
        .iter()
        .zip(subject.roles.roles())
        .all(|(digest, role)| {
            before
                .get(digest.to_text())
                .is_none_or(|was| same_role(was, role))
        });
    if kept { Ok(()) } else { Err(Rule::RoleChanged) }
}

fn same_role(a: &Role, b: &Role) -> bool {
    match (a, b) {
        (Role::Device(_), Role::Device(_)) | (Role::CoSigner, Role::CoSigner) => true,
        (Role::Recovery(a), Role::Recovery(b)) => a == b,
        _ => false,
    }
}

/// The record keys the previous statement lists and this one drops.
fn devices(
    previous: Option<&IdentityState>,
    roles: &RoleStatement,
) -> Result<BTreeSet<RecordKey>, Rule> {
    let listed: Vec<&RecordKey> = roles.record_keys().collect();
    if listed.len() > DEVICES {
        return Err(Rule::Devices);
    }
    let distinct: BTreeSet<&RecordKey> = listed.iter().copied().collect();
    if distinct.len() != listed.len() {
        return Err(Rule::RecordKeyTwice);
    }
    let Some(previous) = previous else {
        return Ok(BTreeSet::new());
    };
    if listed.iter().any(|key| previous.dropped().contains(*key)) {
        return Err(Rule::RecordKeyDropped);
    }
    Ok(previous
        .roles()
        .record_keys()
        .filter(|key| !distinct.contains(key))
        .cloned()
        .collect())
}

/// A device that stays and does not sign keeps its next-key digest (ADR-0017 DR-12).
fn commitments(subject: &Subject<'_>) -> Result<(), Rule> {
    match subject.previous {
        Some(previous) if !recommitted(previous, subject.event, subject.roles).is_empty() => {
            Err(Rule::Recommitted)
        }
        _ => Ok(()),
    }
}

/// The devices of the previous event that `rotation` lists again under another next-key digest,
/// although their key is none of its current keys.
pub(crate) fn recommitted<'p>(
    previous: &'p IdentityState,
    rotation: &Event,
    roles: &RoleStatement,
) -> Vec<&'p RecordKey> {
    let signing: BTreeSet<String> = rotation
        .keys()
        .iter()
        .filter_map(|key| commitment(key).ok())
        .map(|digest| digest.to_text().to_owned())
        .collect();
    let held: BTreeMap<&RecordKey, &str> =
        by_device(previous.key_state().next_digests(), previous.roles())
            .filter(|(_, digest)| !signing.contains(*digest))
            .collect();
    let moved: BTreeSet<&RecordKey> = by_device(rotation.next_digests(), roles)
        .filter(|(key, digest)| held.get(key).is_some_and(|was| was != digest))
        .map(|(key, _)| key)
        .collect();
    previous
        .roles()
        .record_keys()
        .filter(|key| moved.contains(key))
        .collect()
}

/// Each device's record key with the text of its next-key digest.
fn by_device<'a>(
    digests: &'a [Primitive],
    roles: &'a RoleStatement,
) -> impl Iterator<Item = (&'a RecordKey, &'a str)> {
    digests
        .iter()
        .zip(roles.roles())
        .filter_map(|(digest, role)| Some((role.record_key()?, digest.to_text())))
}

fn witnesses(list: &[Primitive], threshold: Option<u128>) -> Result<(), Rule> {
    if list.len() < WITNESSES {
        return Err(Rule::Witnesses);
    }
    if list.len().is_multiple_of(2) {
        return Err(Rule::EvenWitnesses);
    }
    if !list.iter().all(|w| w.code() == WITNESS) {
        return Err(Rule::WitnessKeyType);
    }
    if threshold == Some(majority(list.len())) {
        Ok(())
    } else {
        Err(Rule::WitnessThreshold)
    }
}

/// The smallest count above half of `count`.
pub(crate) fn majority(count: usize) -> u128 {
    u128::try_from(count / 2 + 1).unwrap_or(u128::MAX)
}

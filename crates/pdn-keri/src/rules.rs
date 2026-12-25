//! The rules over an establishment event that read no receipt, each with a refusal of its own.
//! Spec: `pdn-keri/validation`.

use std::collections::{BTreeMap, BTreeSet};

use kerita::event::{Event, Seal};
use kerita::primitive::{Primitive, Refusal};
use kerita::threshold::{Threshold, Weight};

use crate::roles::{DEVICE_KEY, RecordKey, Role, RoleStatement};
use crate::state::IdentityState;

/// The bytes a KEL's events and role statements sum to at most.
pub const SIZE_LIMIT: usize = 67_108_864;
/// The devices a role statement lists at most (ADR-0017 DR-6).
pub const DEVICES: usize = 32;
const WITNESSES: usize = 3;
const NON_TRANSFERABLE: [&str; 2] = ["B", "1AAI"];
const ESTABLISHMENT_ONLY: &str = "EO";

/// The rule an establishment event is refused under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Rule {
    #[error("a delegated event")]
    Delegated,
    #[error("an inception without the establishment-only trait")]
    NotEstablishmentOnly,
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
    #[error("a threshold that is no single clause of fractional weights")]
    Threshold,
    #[error("a weight other than its role's")]
    Weight,
    #[error("more than one external co-signer")]
    CoSigners,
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
    #[error("a device's key of another type than ML-DSA-65")]
    DeviceKeyType,
    #[error("fewer than 3 witnesses")]
    Witnesses,
    #[error("a witness threshold other than a majority")]
    WitnessThreshold,
    #[error("a witness under a transferable code")]
    TransferableWitness,
    #[error("over the size limit")]
    Size,
}

/// What the rules read: the event, its role statement, the previous state, and for each current
/// key that signs the previous next-key slot it exposes.
pub(crate) struct Subject<'a> {
    pub previous: Option<&'a IdentityState>,
    pub event: &'a Event,
    pub roles: &'a RoleStatement,
    pub exposed: &'a [(usize, usize)],
}

/// What an event that passes leaves for the next one; `dropped` holds its own drops alone.
pub(crate) struct Passed {
    pub dropped: BTreeSet<RecordKey>,
    pub size: usize,
}

pub(crate) fn check(subject: &Subject<'_>) -> Result<Passed, Rule> {
    shape(subject)?;
    statement(subject.event, subject.roles)?;
    weights(subject.event, subject.roles)?;
    signers(subject)?;
    carried(subject)?;
    let dropped = devices(subject.previous, subject.roles)?;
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
    if !event.traits().iter().any(|t| t == ESTABLISHMENT_ONLY) {
        return Err(Rule::NotEstablishmentOnly);
    }
    if event.prefix() != event.said() {
        return Err(Rule::NotSelfAddressing);
    }
    let key = match (event.keys(), clause(event.key_threshold())?) {
        ([key], [weight]) if is(*weight, (1, 1)) => key,
        _ => return Err(Rule::InceptionKeys),
    };
    if key.code() == DEVICE_KEY {
        Ok(())
    } else {
        Err(Rule::DeviceKeyType)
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

/// Each signer's key carries the weight the previous event committed at the digest it exposes,
/// and a device's key is an ML-DSA-65 key.
fn signers(subject: &Subject<'_>) -> Result<(), Rule> {
    let Some(previous) = subject.previous else {
        return Ok(());
    };
    let current = clause(subject.event.key_threshold())?;
    let committed = clause(Some(previous.key_state().next_threshold()))?;
    subject.exposed.iter().try_for_each(|&(index, slot)| {
        match (current.get(index), committed.get(slot)) {
            (Some(now), Some(was)) if now == was => {}
            _ => return Err(Rule::CurrentWeight),
        }
        let device = matches!(previous.roles().roles().get(slot), Some(Role::Device(_)));
        let mldsa = subject
            .event
            .keys()
            .get(index)
            .is_some_and(|k| k.code() == DEVICE_KEY);
        if device && !mldsa {
            return Err(Rule::DeviceKeyType);
        }
        Ok(())
    })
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
        .rev()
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

fn witnesses(list: &[Primitive], threshold: Option<u128>) -> Result<(), Rule> {
    if list.len() < WITNESSES {
        return Err(Rule::Witnesses);
    }
    if !list.iter().all(|w| NON_TRANSFERABLE.contains(&w.code())) {
        return Err(Rule::TransferableWitness);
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

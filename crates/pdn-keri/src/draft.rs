//! Drafts of an identity's establishment events from its acts, built to pass the rules, and a
//! witness's receipt attached in the form its list takes. Spec: `pdn-keri/rotations`.

use std::collections::BTreeSet;

use kerita::event::{Draft, Event, Ilk, Seal};
use kerita::message::Message;
use kerita::primitive::{IndexedSignature, Primitive, Refusal};
use kerita::signature;
use kerita::threshold::{Threshold, Weight};

use crate::establishment::Establishment;
use crate::roles::{RecordKey, Recovery, Role, RoleStatement};
use crate::rules::{self, Rule, Subject};
use crate::state::IdentityState;

/// Why an event is not drafted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The draft would break a rule of the validator.
    #[error("{0}")]
    Rule(Rule),
    /// `kerita` does not build the event, as for signers whose weights sum below 1.
    #[error("{0}")]
    Kerita(Refusal),
    /// A signer or an act names nothing of the previous state, a witness is named twice or
    /// listed again, a next key stands where its digest belongs, or a signature does not verify.
    #[error("{0}")]
    Input(&'static str),
}

impl From<Refusal> for Refused {
    fn from(refusal: Refusal) -> Self {
        Self::Kerita(refusal)
    }
}

/// A drafted event with its role statement; the event's text is what its signers sign.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drafted {
    pub event: Event,
    pub roles: RoleStatement,
}

impl Drafted {
    /// The draft as an establishment, once `message` carries its event with its signatures.
    pub fn establishment(&self, message: Message) -> Establishment {
        Establishment::new(message, self.roles.clone())
    }
}

/// What a first device incepts an identity from.
#[derive(Clone, Debug)]
pub struct Inception {
    /// The device's key in the key set, the inception's one current key.
    pub key: Primitive,
    /// The digest of the device's next key.
    pub next: Primitive,
    pub record_key: RecordKey,
    /// The digest of each recovery key, with its kind.
    pub recovery: Vec<(Recovery, Primitive)>,
    pub witnesses: Vec<Primitive>,
}

/// A party that signs a rotation.
#[derive(Clone, Debug)]
pub struct Signer {
    /// The previous event's next-key digest its key is behind, by position.
    pub slot: usize,
    pub key: Primitive,
    /// The digest of its next key, or none when its entry leaves with the rotation.
    pub next: Option<Primitive>,
}

/// One act of a rotation (ADR-0017 DR-6, DR-16, DR-28, DR-29).
#[derive(Clone, Debug)]
pub enum Act {
    Link {
        next: Primitive,
        record_key: RecordKey,
    },
    Revoke {
        record_key: RecordKey,
    },
    ReplaceRecordKey {
        old: RecordKey,
        new: RecordKey,
    },
    AddRecovery {
        kind: Recovery,
        next: Primitive,
    },
    /// `old` is the recovery key's digest in the previous event.
    ReplaceRecovery {
        old: Primitive,
        next: Primitive,
    },
    DropRecovery {
        old: Primitive,
    },
    /// Adds the external co-signer, or replaces the one the previous event commits to.
    SetCoSigner {
        next: Primitive,
    },
    DropCoSigner,
    Witnesses {
        cuts: Vec<Primitive>,
        adds: Vec<Primitive>,
    },
}

/// The digest a next key is committed by.
pub fn commitment(key: &Primitive) -> Result<Primitive, Refusal> {
    rules::commitment(key)
}

pub fn incept(inception: &Inception) -> Result<Drafted, Refused> {
    digests(core::iter::once(&inception.next).chain(inception.recovery.iter().map(|(_, d)| d)))?;
    if twice(&inception.witnesses) {
        return Err(Refused::Input("a witness named twice"));
    }
    let entries: Vec<(Primitive, Role)> = core::iter::once((
        inception.next.clone(),
        Role::Device(inception.record_key.clone()),
    ))
    .chain(
        inception
            .recovery
            .iter()
            .map(|(kind, digest)| (digest.clone(), Role::Recovery(*kind))),
    )
    .collect();
    let (next_digests, next_threshold, roles) = committed(entries)?;
    let event = Event::build(
        Ilk::Inception,
        Draft {
            key_threshold: Some(Threshold::weighted(vec![vec![Weight::new(1, 1)?]])?),
            keys: vec![inception.key.clone()],
            next_threshold: Some(next_threshold),
            next_digests,
            witness_threshold: rules::majority(inception.witnesses.len()),
            witnesses: inception.witnesses.clone(),
            traits: vec!["EO".to_owned()],
            seals: vec![Seal::Digest(roles.said().clone())],
            ..Draft::default()
        },
    )?;
    passing(None, event, roles, &[])
}

/// A rotation that follows `previous`, signed by `signers` and carrying `acts`.
pub fn rotate(
    previous: &IdentityState,
    signers: &[Signer],
    acts: &[Act],
) -> Result<Drafted, Refused> {
    let state = previous.key_state();
    let mut signers: Vec<&Signer> = signers.iter().collect();
    signers.sort_by_key(|s| s.slot);
    let committed_weights = rules::clause(Some(state.next_threshold())).map_err(Refused::Rule)?;
    let current = signers
        .iter()
        .map(|signer| {
            let behind = state.next_digests().get(signer.slot);
            if behind != Some(&rules::commitment(&signer.key)?) {
                return Err(Refused::Input(
                    "a signer whose key is not behind its digest",
                ));
            }
            committed_weights
                .get(signer.slot)
                .copied()
                .ok_or(Refused::Input("a signer at no digest"))
        })
        .collect::<Result<Vec<Weight>, Refused>>()?;
    if signers
        .windows(2)
        .any(|pair| matches!(pair, [a, b] if a.slot == b.slot))
    {
        return Err(Refused::Input("2 signers at one digest"));
    }
    digests(fresh(&signers, acts))?;
    let entries = Entries::of(previous, &signers).with(acts)?;
    let (cuts, adds) = witness_changes(acts);
    let list = changed_list(state.witnesses(), &cuts, &adds)?;
    let (next_digests, next_threshold, roles) = committed(entries.finish())?;
    let event = Event::build(
        Ilk::Rotation,
        Draft {
            prefix: Some(state.prefix().clone()),
            sn: state.sn().saturating_add(1),
            prior: Some(state.said().clone()),
            key_threshold: Some(Threshold::weighted(vec![current])?),
            keys: signers.iter().map(|s| s.key.clone()).collect(),
            next_threshold: Some(next_threshold),
            next_digests,
            witness_threshold: rules::majority(list.len()),
            cuts,
            adds,
            seals: vec![Seal::Digest(roles.said().clone())],
            ..Draft::default()
        },
    )?;
    let exposed: Vec<(usize, usize)> = signers.iter().map(|s| s.slot).enumerate().collect();
    passing(Some(previous), event, roles, &exposed)
}

/// `message` with a witness's receipt attached: an indexed signature where the list the event
/// sets holds the witness, a receipt couple where `previous`, the witness list of the previous
/// establishment event, alone holds it.
pub fn receipt(
    message: &Message,
    previous: &[Primitive],
    witness: &Primitive,
    signed: &Primitive,
) -> Result<Message, Refused> {
    if !signature::plain_verifies(witness, message.event().text().as_bytes(), signed) {
        return Err(Refused::Input("a receipt that does not verify"));
    }
    let list = rules::witness_list(previous, message.event());
    match list.iter().position(|w| w == witness) {
        Some(index) => {
            let index = u32::try_from(index).map_err(|_| Refused::Input("a witness index"))?;
            let indexed = IndexedSignature::new(witness, index, Some(index), signed.raw())?;
            Ok(message.clone().witnessed(indexed))
        }
        None if previous.contains(witness) => {
            Ok(message.clone().receipted(witness.clone(), signed.clone()))
        }
        None => Err(Refused::Input("a receipt by a witness of neither list")),
    }
}

/// The next keys of a rotation as it is drafted: the previous commitments in their order, each
/// kept, replaced or left out, and what the acts add after them.
struct Entries {
    kept: Vec<Option<(Primitive, Role)>>,
    before: Vec<Primitive>,
    added: Vec<(Primitive, Role)>,
}

impl Entries {
    fn of(previous: &IdentityState, signers: &[&Signer]) -> Self {
        let before = previous.key_state().next_digests().to_vec();
        let kept = before
            .iter()
            .zip(previous.roles().roles())
            .enumerate()
            .map(
                |(slot, (digest, role))| match signers.iter().find(|signer| signer.slot == slot) {
                    Some(signer) => signer.next.clone().map(|next| (next, role.clone())),
                    None => Some((digest.clone(), role.clone())),
                },
            )
            .collect();
        Self {
            kept,
            before,
            added: Vec::new(),
        }
    }

    fn with(mut self, acts: &[Act]) -> Result<Self, Refused> {
        for act in acts {
            self.apply(act)?;
        }
        Ok(self)
    }

    fn apply(&mut self, act: &Act) -> Result<(), Refused> {
        match act {
            Act::Link { next, record_key } => self.add(next, Role::Device(record_key.clone())),
            Act::AddRecovery { kind, next } => self.add(next, Role::Recovery(*kind)),
            Act::Revoke { record_key } => {
                *self.device(record_key)? = None;
            }
            Act::ReplaceRecordKey { old, new } => {
                if let Some((_, role)) = self.device(old)? {
                    *role = Role::Device(new.clone());
                }
            }
            Act::ReplaceRecovery { old, next } => {
                if let Some((digest, _)) = self.recovery(old)? {
                    *digest = next.clone();
                }
            }
            Act::DropRecovery { old } => {
                *self.recovery(old)? = None;
            }
            Act::SetCoSigner { next } => {
                let replaced = self
                    .co_signer()
                    .and_then(Option::as_mut)
                    .map(|(digest, _)| *digest = next.clone());
                if replaced.is_none() {
                    self.add(next, Role::CoSigner);
                }
            }
            Act::DropCoSigner => {
                *self
                    .co_signer()
                    .ok_or(Refused::Input("no external co-signer to drop"))? = None;
            }
            Act::Witnesses { .. } => {}
        }
        Ok(())
    }

    fn add(&mut self, next: &Primitive, role: Role) {
        self.added.push((next.clone(), role));
    }

    fn device(&mut self, key: &RecordKey) -> Result<&mut Option<(Primitive, Role)>, Refused> {
        self.kept
            .iter_mut()
            .find(|entry| matches!(entry, Some((_, Role::Device(k))) if k == key))
            .ok_or(Refused::Input(
                "a record key the previous event does not list",
            ))
    }

    /// The recovery key the previous event commits to by the digest `old`.
    fn recovery(&mut self, old: &Primitive) -> Result<&mut Option<(Primitive, Role)>, Refused> {
        self.before
            .iter()
            .position(|digest| digest == old)
            .and_then(|slot| self.kept.get_mut(slot))
            .filter(|entry| matches!(entry, Some((_, Role::Recovery(_)))))
            .ok_or(Refused::Input(
                "a recovery key the previous event does not commit to",
            ))
    }

    fn co_signer(&mut self) -> Option<&mut Option<(Primitive, Role)>> {
        self.kept
            .iter_mut()
            .find(|entry| matches!(entry, Some((_, Role::CoSigner))))
    }

    fn finish(self) -> Vec<(Primitive, Role)> {
        self.kept.into_iter().flatten().chain(self.added).collect()
    }
}

/// The next-key digests a rotation's signers and acts bring.
fn fresh<'a>(signers: &'a [&Signer], acts: &'a [Act]) -> impl Iterator<Item = &'a Primitive> {
    let brought = acts.iter().filter_map(|act| match act {
        Act::Link { next, .. }
        | Act::AddRecovery { next, .. }
        | Act::ReplaceRecovery { next, .. }
        | Act::SetCoSigner { next } => Some(next),
        Act::Revoke { .. }
        | Act::ReplaceRecordKey { .. }
        | Act::DropRecovery { .. }
        | Act::DropCoSigner
        | Act::Witnesses { .. } => None,
    });
    signers
        .iter()
        .filter_map(|s| s.next.as_ref())
        .chain(brought)
}

/// Refuses a next key given where its digest stands: `kerita` refuses an event that commits to
/// no digest, and exposes a digest under the crate's code alone.
fn digests<'a>(mut next: impl Iterator<Item = &'a Primitive>) -> Result<(), Refused> {
    if next.all(|digest| digest.code() == rules::DIGEST) {
        Ok(())
    } else {
        Err(Refused::Input("a next key where its digest stands"))
    }
}

/// The list a rotation sets, refused where `kerita` refuses its cuts and adds.
fn changed_list(
    previous: &[Primitive],
    cuts: &[Primitive],
    adds: &[Primitive],
) -> Result<Vec<Primitive>, Refused> {
    if twice(cuts) || twice(adds) {
        return Err(Refused::Input("a witness named twice"));
    }
    if !cuts.iter().all(|w| previous.contains(w)) {
        return Err(Refused::Input(
            "a cut of a witness the previous event does not list",
        ));
    }
    if adds.iter().any(|w| previous.contains(w)) {
        return Err(Refused::Input(
            "an add of a witness the previous event lists",
        ));
    }
    Ok(rules::listed(previous, cuts, adds))
}

fn twice(witnesses: &[Primitive]) -> bool {
    let distinct: BTreeSet<&str> = witnesses.iter().map(Primitive::to_text).collect();
    distinct.len() != witnesses.len()
}

fn witness_changes(acts: &[Act]) -> (Vec<Primitive>, Vec<Primitive>) {
    acts.iter().fold((Vec::new(), Vec::new()), |mut both, act| {
        if let Act::Witnesses { cuts, adds } = act {
            both.0.extend(cuts.iter().cloned());
            both.1.extend(adds.iter().cloned());
        }
        both
    })
}

/// The next-key digests of an event, their threshold under the weights of their roles, and the
/// role statement that gives those roles.
fn committed(
    entries: Vec<(Primitive, Role)>,
) -> Result<(Vec<Primitive>, Threshold, RoleStatement), Refused> {
    let count = |wanted: fn(&Role) -> bool| entries.iter().filter(|(_, r)| wanted(r)).count();
    let devices = count(|r| matches!(r, Role::Device(_)));
    let co_signers = count(|r| matches!(r, Role::CoSigner));
    let weights = entries
        .iter()
        .map(|(_, role)| {
            let (numerator, denominator) = rules::weight_of(role, devices, co_signers);
            Weight::new(numerator, denominator)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (digests, roles): (Vec<Primitive>, Vec<Role>) = entries.into_iter().unzip();
    Ok((
        digests,
        Threshold::weighted(vec![weights])?,
        RoleStatement::new(roles)?,
    ))
}

fn passing(
    previous: Option<&IdentityState>,
    event: Event,
    roles: RoleStatement,
    exposed: &[(usize, usize)],
) -> Result<Drafted, Refused> {
    rules::check(&Subject {
        previous,
        event: &event,
        roles: &roles,
        exposed,
    })
    .map_err(Refused::Rule)?;
    Ok(Drafted { event, roles })
}

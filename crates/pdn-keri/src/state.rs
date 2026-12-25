//! An identity's state after its latest accepted establishment event, and the 2 questions an
//! establishment that follows it is asked. Spec: `pdn-keri/validation`.

use std::collections::BTreeSet;

use kerita::event::Event;
use kerita::message::Message;
use kerita::primitive::Primitive;
use kerita::signature;
use kerita::state::{Context, KeyState, Validator};

use crate::establishment::Establishment;
use crate::roles::{RecordKey, RoleStatement};
use crate::rules::{self, Rule, Subject};

/// Why an establishment does not advance the identity state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// `kerita`'s verdict on the event, as it gave it.
    Kerita(kerita::state::Verdict),
    /// The event waits for receipts of the previous establishment event's witnesses.
    AwaitingPreviousReceipts,
    /// The event breaks a rule; no receipt changes that.
    Refused(Rule),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityState {
    key_state: KeyState,
    roles: RoleStatement,
    dropped: BTreeSet<RecordKey>,
    size: usize,
}

impl IdentityState {
    /// The state `establishment` reaches once receipted, under every rule that reads no
    /// receipt: what a witness asks before it receipts, and a signer of a draft.
    pub fn before_receipts(
        state: Option<&Self>,
        establishment: &Establishment,
        accepted: &[Event],
    ) -> Result<Self, Verdict> {
        let next = Self::passed(state, establishment, accepted)?;
        Ok(next.after(dropped(state)))
    }

    /// The state after `establishment`, under every rule, the receipt rules among them.
    pub fn accept(
        state: Option<&Self>,
        establishment: &Establishment,
        accepted: &[Event],
    ) -> Result<Self, Verdict> {
        let next = Self::receipted(state, establishment, accepted)?;
        Ok(next.after(dropped(state)))
    }

    /// As [`Self::before_receipts`], with the record keys this establishment drops alone.
    fn passed(
        state: Option<&Self>,
        establishment: &Establishment,
        accepted: &[Event],
    ) -> Result<Self, Verdict> {
        let message = establishment.message();
        // As a witness's, so that a broken rule is refused whatever receipts the event lacks.
        let key_state = asked(state, message, accepted, Validator::Witness)?;
        let exposed = exposed(state, message.event(), &key_state)?;
        let passed = rules::check(&Subject {
            previous: state,
            event: message.event(),
            roles: establishment.roles(),
            exposed: &exposed,
        })
        .map_err(Verdict::Refused)?;
        Ok(Self {
            key_state,
            roles: establishment.roles().clone(),
            dropped: passed.dropped,
            size: passed.size,
        })
    }

    /// As [`Self::accept`], with the record keys this establishment drops alone.
    fn receipted(
        state: Option<&Self>,
        establishment: &Establishment,
        accepted: &[Event],
    ) -> Result<Self, Verdict> {
        let next = Self::passed(state, establishment, accepted)?;
        let message = establishment.message();
        asked(state, message, accepted, Validator::Remote)?;
        match state {
            Some(previous) if !previous_receipted(message, &next.key_state, previous) => {
                Err(Verdict::AwaitingPreviousReceipts)
            }
            _ => Ok(next),
        }
    }

    /// The state with the record keys dropped before it beside its own.
    fn after(mut self, mut before: BTreeSet<RecordKey>) -> Self {
        before.extend(core::mem::take(&mut self.dropped));
        self.dropped = before;
        self
    }

    pub fn key_state(&self) -> &KeyState {
        &self.key_state
    }

    /// The role statement of the latest accepted event: the roles of its next keys.
    pub fn roles(&self) -> &RoleStatement {
        &self.roles
    }

    /// The record keys rotations dropped, which no later role statement lists.
    pub fn dropped(&self) -> &BTreeSet<RecordKey> {
        &self.dropped
    }

    /// The bytes the size limit has counted: the events' texts and their role statements'.
    pub fn size(&self) -> usize {
        self.size
    }
}

/// The identity state a KEL's establishments fold to, each accepted in turn under every rule,
/// with the accepted events; the first that is not accepted stops the fold with its verdict.
pub fn fold<'e>(
    establishments: impl IntoIterator<Item = &'e Establishment>,
) -> Result<Option<(IdentityState, Vec<Event>)>, Verdict> {
    establishments.into_iter().try_fold(
        None::<(IdentityState, Vec<Event>)>,
        |folded, establishment| {
            let (state, mut events) = folded.map_or((None, Vec::new()), |(s, e)| (Some(s), e));
            let next = IdentityState::receipted(state.as_ref(), establishment, &events)?;
            events.push(establishment.message().event().clone());
            // The dropped keys move along: a copy for each event is quadratic in the KEL.
            let before = state.map(|s| s.dropped).unwrap_or_default();
            Ok(Some((next.after(before), events)))
        },
    )
}

fn dropped(state: Option<&IdentityState>) -> BTreeSet<RecordKey> {
    state.map(|s| s.dropped.clone()).unwrap_or_default()
}

fn asked(
    state: Option<&IdentityState>,
    message: &Message,
    accepted: &[Event],
    validator: Validator,
) -> Result<KeyState, Verdict> {
    let context = Context {
        accepted,
        delegator: &[],
        validator,
    };
    KeyState::accept(state.map(IdentityState::key_state), message, context).map_err(Verdict::Kerita)
}

/// For each current key of a rotation, the previous next-key slot its signature exposes: a key
/// that has not signed leaves the rotation waiting, and one under no commitment that signs
/// refuses it. A committed key whose signature exposes nothing has not signed.
fn exposed(
    state: Option<&IdentityState>,
    event: &Event,
    key_state: &KeyState,
) -> Result<Vec<(usize, usize)>, Verdict> {
    let Some(previous) = state else {
        return Ok(Vec::new());
    };
    let next: BTreeSet<&str> = texts(previous.key_state.next_digests());
    let committed = |index: usize| {
        event
            .keys()
            .get(index)
            .and_then(|key| rules::commitment(key).ok())
            .is_some_and(|digest| next.contains(digest.to_text()))
    };
    let slots = key_state
        .signers()
        .iter()
        .filter_map(|signer| {
            let index = usize::try_from(signer.index).ok();
            match (index, signer.exposed.map(usize::try_from)) {
                (Some(index), Some(Ok(slot))) => Some(Ok((index, slot))),
                (Some(index), None) if committed(index) => None,
                _ => Some(Err(Verdict::Refused(Rule::Uncommitted))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    if slots.len() < event.keys().len() {
        return Err(Verdict::Kerita(kerita::state::Verdict::AwaitingSignatures));
    }
    Ok(slots)
}

/// Whether the witnesses whose receipts `message` carries hold a majority of the previous list:
/// by an indexed signature into the list the event sets, or by a couple, each witness once. A
/// couple under an AID the previous list does not hold is not verified.
fn previous_receipted(message: &Message, next: &KeyState, previous: &IdentityState) -> bool {
    let event = message.event();
    // One list under one majority (`Rule::WitnessThreshold`): `kerita`'s count answers for both.
    if event.cuts().is_empty() && event.adds().is_empty() {
        return true;
    }
    let text = event.text().as_bytes();
    let list = texts(previous.key_state.witnesses());
    let indexed = message.witness_signatures().iter().filter_map(|s| {
        usize::try_from(s.index())
            .ok()
            .and_then(|index| next.witnesses().get(index))
            .filter(|w| list.contains(w.to_text()) && signature::indexed_verifies(w, text, s))
    });
    let counted: BTreeSet<&str> = indexed.map(Primitive::to_text).collect();
    let coupled = message
        .receipts()
        .iter()
        .fold(counted, |mut counted, (witness, signed)| {
            if list.contains(witness.to_text())
                && !counted.contains(witness.to_text())
                && signature::plain_verifies(witness, text, signed)
            {
                counted.insert(witness.to_text());
            }
            counted
        });
    u128::try_from(coupled.len()).is_ok_and(|n| n >= previous.key_state.witness_threshold())
}

fn texts(items: &[Primitive]) -> BTreeSet<&str> {
    items.iter().map(Primitive::to_text).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a test fails by panicking")]
mod tests {
    use kerita::primitive::IndexedSignature;
    use ml_dsa::{Keypair as _, MlDsa65, SigningKey};

    use super::*;
    use crate::draft::{self, Drafted, Inception, Refused, Signer};

    fn key(name: &str) -> SigningKey<MlDsa65> {
        let seed: [u8; 32] = blake3::hash(name.as_bytes()).into();
        SigningKey::from_seed(&seed.into())
    }

    fn public(key: &SigningKey<MlDsa65>) -> Primitive {
        Primitive::new("2AAE", &key.verifying_key().encode()).unwrap()
    }

    fn commitment(key: &SigningKey<MlDsa65>) -> Primitive {
        draft::commitment(&public(key)).unwrap()
    }

    /// `drafted` signed by its one current key, without receipts.
    fn signed(drafted: &Drafted, key: &SigningKey<MlDsa65>) -> Establishment {
        let text = drafted.event.text().as_bytes();
        let signature = key.expanded_key().sign_deterministic(text, &[]).unwrap();
        let public = public(key);
        let indexed = IndexedSignature::new(&public, 0, Some(0), &signature.encode()).unwrap();
        let message = Message::new(drafted.event.clone())
            .signed(&public, indexed)
            .unwrap();
        drafted.establishment(message)
    }

    /// A rotation that brings the sum to exactly 67,108,864 bytes is accepted, and one that
    /// brings it a byte further refused, by the validator and by the drafting. The sum before it
    /// is set by hand: a KEL that long takes a debug build half a minute.
    #[test]
    fn a_rotation_at_the_size_limit_is_accepted_and_one_past_it_refused() {
        let [first, second, third] = ["first", "second", "third"].map(key);
        let inception = draft::incept(&Inception {
            key: public(&first),
            next: commitment(&second),
            record_key: RecordKey::new(&public(&key("record"))).unwrap(),
            recovery: Vec::new(),
            witnesses: ["w1", "w2", "w3"]
                .map(|w| Primitive::new("B", blake3::hash(w.as_bytes()).as_bytes()).unwrap())
                .to_vec(),
        })
        .unwrap();
        let inception = signed(&inception, &first);
        let mut state = IdentityState::before_receipts(None, &inception, &[]).unwrap();
        assert_eq!(state.size(), inception.size());

        let signer = [Signer {
            slot: 0,
            key: public(&second),
            next: Some(commitment(&third)),
        }];
        let rotate = |state: &IdentityState| draft::rotate(state, &signer, &[]);
        let rotation = signed(&rotate(&state).unwrap(), &second);
        let accepted = [inception.message().event().clone()];
        let ask = |state: &IdentityState| {
            IdentityState::before_receipts(Some(state), &rotation, &accepted)
                .map(|next| next.size())
        };

        state.size = 67_108_864 - rotation.size();
        assert_eq!(ask(&state), Ok(67_108_864));
        assert!(rotate(&state).is_ok());
        state.size += 1;
        assert_eq!(ask(&state), Err(Verdict::Refused(Rule::Size)));
        assert_eq!(rotate(&state), Err(Refused::Rule(Rule::Size)));
    }
}

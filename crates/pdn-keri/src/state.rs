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

    /// The state after `establishment`, under every rule, the receipt rules among them.
    pub fn accept(
        state: Option<&Self>,
        establishment: &Establishment,
        accepted: &[Event],
    ) -> Result<Self, Verdict> {
        let next = Self::before_receipts(state, establishment, accepted)?;
        let message = establishment.message();
        asked(state, message, accepted, Validator::Remote)?;
        match state {
            Some(previous) if !previous_receipted(message, &next.key_state, previous) => {
                Err(Verdict::AwaitingPreviousReceipts)
            }
            _ => Ok(next),
        }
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
            let next = IdentityState::accept(state.as_ref(), establishment, &events)?;
            events.push(establishment.message().event().clone());
            Ok(Some((next, events)))
        },
    )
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
    let committed = |index: usize| {
        event
            .keys()
            .get(index)
            .and_then(|key| rules::commitment(key).ok())
            .is_some_and(|digest| previous.key_state.next_digests().contains(&digest))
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
    let list = previous.key_state.witnesses();
    let indexed = message.witness_signatures().iter().filter_map(|s| {
        usize::try_from(s.index())
            .ok()
            .and_then(|index| next.witnesses().get(index))
            .filter(|w| list.contains(w) && signature::indexed_verifies(w, text, s))
    });
    let counted: BTreeSet<&str> = indexed.map(Primitive::to_text).collect();
    let coupled = message
        .receipts()
        .iter()
        .fold(counted, |mut counted, (witness, signed)| {
            if list.contains(witness)
                && !counted.contains(witness.to_text())
                && signature::plain_verifies(witness, text, signed)
            {
                counted.insert(witness.to_text());
            }
            counted
        });
    u128::try_from(coupled.len()).is_ok_and(|n| n >= previous.key_state.witness_threshold())
}

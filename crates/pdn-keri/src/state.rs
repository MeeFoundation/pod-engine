//! An identity's state after its latest accepted establishment event, and the 2 questions an
//! establishment that follows it is asked. Spec: `pdn-keri/validation`.

use alloc::borrow::Borrow;
use alloc::collections::BTreeSet;
use alloc::vec;
use alloc::vec::Vec;

use kerita::event::Event;
use kerita::message::Message;
use kerita::primitive::Primitive;
use kerita::state::{Context, KeyState, Validator, receipted};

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

/// What the next establishment is checked against, and all of the KEL its validator keeps in
/// memory: of the accepted events themselves only their SAIDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityState {
    key_state: KeyState,
    roles: RoleStatement,
    accepted: Vec<Primitive>,
    dropped: BTreeSet<RecordKey>,
    size: usize,
}

impl IdentityState {
    /// The key state `establishment` reaches once receipted, under every rule that reads no
    /// receipt: what a witness asks before it receipts, and a signer of a draft.
    pub fn before_receipts(
        state: Option<&Self>,
        establishment: &Establishment,
    ) -> Result<KeyState, Verdict> {
        Ok(Self::passed(state, establishment)?.key_state)
    }

    /// The state after `establishment`, under every rule, the receipt rules among them. An
    /// establishment that is refused or waits hands `state` back unchanged, with the verdict.
    #[allow(
        clippy::result_large_err,
        reason = "the state is as large when it advances"
    )]
    pub fn advance(
        state: Option<Self>,
        establishment: &Establishment,
    ) -> Result<Self, (Option<Self>, Verdict)> {
        match Self::receipted(state.as_ref(), establishment) {
            Ok(next) => Ok(next.after(state)),
            Err(verdict) => Err((state, verdict)),
        }
    }

    /// The state under the rules before receipts, holding of the KEL's history what this event
    /// adds alone.
    fn passed(state: Option<&Self>, establishment: &Establishment) -> Result<Self, Verdict> {
        let message = establishment.message();
        let event = message.event();
        let before = state.map(Self::key_state);
        let accepted = state.map_or(&[][..], Self::accepted);
        // The place first: a rule read against another event than the previous one says nothing.
        KeyState::placed(before, message, accepted).map_err(Verdict::Kerita)?;
        let passed = rules::check(&Subject {
            previous: state,
            event,
            roles: establishment.roles(),
        })
        .map_err(Verdict::Refused)?;
        let context = Context {
            accepted,
            delegator: &[],
            // So that a broken rule is refused whatever receipts the event lacks.
            validator: Validator::Witness,
        };
        let key_state = KeyState::accept(before, message, context).map_err(Verdict::Kerita)?;
        if let Some(previous) = state {
            let exposed = exposed(event, &key_state)?;
            rules::signers(previous, event, &exposed).map_err(Verdict::Refused)?;
        }
        Ok(Self {
            key_state,
            roles: establishment.roles().clone(),
            accepted: vec![event.said().clone()],
            dropped: passed.dropped,
            size: passed.size,
        })
    }

    /// As [`Self::passed`], under every rule.
    fn receipted(state: Option<&Self>, establishment: &Establishment) -> Result<Self, Verdict> {
        let next = Self::passed(state, establishment)?;
        let message = establishment.message();
        next.key_state
            .confirmed(message, &[])
            .map_err(Verdict::Kerita)?;
        match state {
            Some(previous) if !previous_receipted(message, &next.key_state, previous) => {
                Err(Verdict::AwaitingPreviousReceipts)
            }
            _ => Ok(next),
        }
    }

    /// The state with the history of `before` ahead of its own, moved: a copy for each event is
    /// quadratic in the KEL.
    fn after(self, before: Option<Self>) -> Self {
        let Some(Self {
            mut accepted,
            mut dropped,
            ..
        }) = before
        else {
            return self;
        };
        accepted.extend(self.accepted);
        dropped.extend(self.dropped);
        Self {
            accepted,
            dropped,
            ..self
        }
    }

    pub fn key_state(&self) -> &KeyState {
        &self.key_state
    }

    /// The role statement of the latest accepted event: the roles of its next keys.
    pub fn roles(&self) -> &RoleStatement {
        &self.roles
    }

    /// The accepted events' SAIDs, each at its event's sequence number.
    pub fn accepted(&self) -> &[Primitive] {
        &self.accepted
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

/// The state after `establishments`, each taken in turn from `state` on by
/// [`IdentityState::advance`]; the first that is refused or waits stops the fold, which hands back
/// the state it reached with that verdict. An establishment given by value is dropped before the
/// next one is taken.
#[allow(
    clippy::result_large_err,
    reason = "the state is as large when the fold ends"
)]
pub fn fold<E: Borrow<Establishment>>(
    state: Option<IdentityState>,
    establishments: impl IntoIterator<Item = E>,
) -> Result<Option<IdentityState>, (Option<IdentityState>, Verdict)> {
    establishments
        .into_iter()
        .try_fold(state, |state, establishment| {
            IdentityState::advance(state, establishment.borrow()).map(Some)
        })
}

/// For each current key of a rotation, the previous next-key slot its signature exposes: a key
/// that has not signed leaves the rotation waiting, and one whose signature exposes nothing has
/// not signed.
fn exposed(event: &Event, key_state: &KeyState) -> Result<Vec<(usize, usize)>, Verdict> {
    let slots: Vec<(usize, usize)> = key_state
        .signers()
        .iter()
        .filter_map(|signer| {
            let index = usize::try_from(signer.index).ok()?;
            Some((index, usize::try_from(signer.exposed?).ok()?))
        })
        .collect();
    if slots.len() < event.keys().len() {
        return Err(Verdict::Kerita(kerita::state::Verdict::AwaitingSignatures));
    }
    Ok(slots)
}

/// Whether the witnesses whose receipts `message` carries hold a majority of the previous list.
fn previous_receipted(message: &Message, next: &KeyState, previous: &IdentityState) -> bool {
    let event = message.event();
    let previous = &previous.key_state;
    // One list under one majority (`Rule::WitnessThreshold`): `kerita`'s count answers for both.
    event.cuts().is_empty() && event.adds().is_empty()
        || receipted(
            message,
            next.witnesses(),
            previous.witnesses(),
            previous.witness_threshold(),
        )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a test fails by panicking")]
mod tests {
    use kerita::primitive::{IndexedSignature, Primitive};
    use ml_dsa::{Keypair as _, MlDsa65, SigningKey};

    use super::*;
    use crate::draft::{self, Drafted, Inception, KeyCommitment, Refused, Signer};

    fn key(name: &str) -> SigningKey<MlDsa65> {
        let seed: [u8; 32] = blake3::hash(name.as_bytes()).into();
        SigningKey::from_seed(&seed.into())
    }

    fn public(key: &SigningKey<MlDsa65>) -> Primitive {
        Primitive::new("2AAE", &key.verifying_key().encode()).unwrap()
    }

    fn commitment(key: &SigningKey<MlDsa65>) -> KeyCommitment {
        KeyCommitment::new(&public(key)).unwrap()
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
                .map(|w| Primitive::new("2AAD", public(&key(w)).raw()).unwrap())
                .to_vec(),
        })
        .unwrap();
        let inception = signed(&inception, &first);
        let mut state = IdentityState::passed(None, &inception).unwrap();
        assert_eq!(state.size(), inception.size());

        let signer = [Signer {
            slot: 0,
            key: public(&second),
            next: Some(commitment(&third)),
        }];
        let rotate = |state: &IdentityState| draft::rotate(state, &signer, &[]);
        let rotation = signed(&rotate(&state).unwrap(), &second);
        let ask = |state: &IdentityState| {
            IdentityState::passed(Some(state), &rotation).map(|next| next.size())
        };

        state.size = 67_108_864 - rotation.size();
        assert_eq!(ask(&state), Ok(67_108_864));
        assert!(rotate(&state).is_ok());
        state.size += 1;
        assert_eq!(ask(&state), Err(Verdict::Refused(Rule::Size)));
        assert_eq!(rotate(&state), Err(Refused::Rule(Rule::Size)));
    }
}

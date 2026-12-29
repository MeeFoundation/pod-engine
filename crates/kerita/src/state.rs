//! Key state: a KEL folded event by event, and the verdict for an event that does not advance
//! it. The checks run in keripy's order, so the answer to an event is keripy's answer, but for
//! the deviations the conformance spec lists. Spec: `kerita/key-state`.

use alloc::borrow::ToOwned;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;
use core::borrow::Borrow;

use crate::event::{DIGESTS, Event, Ilk, KEYS, Seal};
use crate::message::Message;
use crate::primitive::{IndexedSignature, Primitive, Refusal};
use crate::signature;
use crate::threshold::Threshold;

/// Why an event does not advance the key state; each answer is keripy's, named beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The event accepted at its position, again: keripy raises nothing. Signatures and receipts
    /// it carries beyond the accepted event's are the caller's to keep.
    Duplicate,
    /// Another event at a position already taken, its signatures not checked, so no proof of
    /// duplicity: keripy's `LikelyDuplicitousError`. The accepted event stays.
    LikelyDuplicitous {
        accepted: Primitive,
        rival: Box<Message>,
    },
    /// The event waits for the prior event at this sequence number: keripy's `OutOfOrderError`.
    AwaitingPrior { sn: u128 },
    /// The event waits for more signatures: keripy's `MissingSignatureError`.
    AwaitingSignatures,
    /// The event waits for more witness receipts: keripy's `MissingWitnessSignatureError`.
    AwaitingReceipts,
    /// The delegated event waits for its delegator to approve it: keripy's
    /// `MissingDelegationError`.
    AwaitingDelegator { delegator: Primitive },
    /// The event is refused: keripy's `ValidationError` and its kin, or a refusal to read it.
    Refused(Refusal),
}

impl From<Refusal> for Verdict {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// A key that signed an event, once per index into the event's keys: for a rotation, the prior
/// next-key slot its signature exposed, checked against the digest committed there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub index: u32,
    pub exposed: Option<u32>,
}

/// An AID's key state after its latest accepted event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyState {
    prefix: Primitive,
    sn: u128,
    said: Primitive,
    ilk: Ilk,
    keys: Vec<Primitive>,
    key_threshold: Threshold,
    next_digests: Vec<Primitive>,
    next_threshold: Threshold,
    witnesses: Vec<Primitive>,
    witness_threshold: u128,
    establishment_only: bool,
    delegator: Option<Primitive>,
    signers: Vec<Slot>,
    seals: Vec<Seal>,
}

/// What an event is checked against besides its own key state: the SAIDs of the AID's accepted
/// events so far and, for a delegated AID, its delegator's accepted events — both in order, the
/// caller's to keep — and who checks it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Context<'a> {
    pub accepted: &'a [Primitive],
    pub delegator: &'a [Event],
    pub validator: Validator,
}

/// Who checks an event. A controller or a witness accepts it without witness receipts and
/// without its delegator's approval, as KERI does, so that a witness can give its receipt and a
/// delegate ask for the approval. keripy's rule for an own event that arrives from another
/// source is the caller's, whose transport knows the source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Validator {
    /// Any validator given an event from another node, its own AID's event included.
    #[default]
    Remote,
    /// The node that created the event, for an AID it controls.
    Controller,
    /// A witness of the AID, given the event by its controller to receipt.
    Witness,
}

impl KeyState {
    /// The key state after `message`, which follows `state` — or incepts the AID when `state` is
    /// `None`.
    pub fn accept(
        state: Option<&Self>,
        message: &Message,
        context: Context<'_>,
    ) -> Result<Self, Verdict> {
        Self::placed(state, message, context.accepted)?;
        let next = match state {
            None => incept(message),
            Some(state) => state.advance(message),
        }?;
        if context.validator == Validator::Remote {
            next.confirmed(message, context.delegator)?;
        }
        Ok(next)
    }

    /// Whether the event of `message` is the one that follows `state`, or an inception when
    /// `state` is `None`: what [`Self::accept`] asks first, before any signature is verified.
    pub fn placed(
        state: Option<&Self>,
        message: &Message,
        accepted: &[Primitive],
    ) -> Result<(), Verdict> {
        let event = message.event();
        if event.ilk() == Ilk::Receipt {
            return Err(refused("a receipt is no event of a KEL"));
        }
        // Before the position: keripy finds the key state by the event's prefix, so another AID's
        // event never meets this one's positions.
        if state.is_some_and(|s| event.prefix() != &s.prefix) {
            return Err(refused("an event of another AID"));
        }
        if event.ilk().is_inception() && event.sn() != 0 {
            return Err(refused("an inception past sequence number 0"));
        }
        if let Some(verdict) = position(state, message, accepted) {
            return Err(verdict);
        }
        let Some(state) = state else {
            return if event.ilk().is_inception() {
                Ok(())
            } else {
                Err(Verdict::AwaitingPrior { sn: 0 })
            };
        };
        // keripy's `transferable`: a non-transferable prefix commits to no next key either.
        if state.next_digests.is_empty() {
            return Err(refused("an event of an AID that commits to no next key"));
        }
        if event.prior() != Some(&state.said) {
            return Err(refused("a prior digest other than the latest event's SAID"));
        }
        Ok(())
    }

    /// What a [`Validator::Remote`] asks beyond a [`Validator::Witness`] of the event this key
    /// state is after: the receipts `message` carries, then the approval in the `delegator`'s
    /// events. The signatures are not verified again.
    pub fn confirmed(&self, message: &Message, delegator: &[Event]) -> Result<(), Verdict> {
        let event = message.event();
        if event.said() != &self.said {
            return Err(refused("another event than the latest accepted one"));
        }
        if !receipted(
            message,
            &self.witnesses,
            &self.witnesses,
            self.witness_threshold,
        ) {
            return Err(Verdict::AwaitingReceipts);
        }
        match &self.delegator {
            Some(by) if event.ilk() != Ilk::Interaction => approved(event, by, delegator),
            _ => Ok(()),
        }
    }

    pub fn prefix(&self) -> &Primitive {
        &self.prefix
    }

    pub fn sn(&self) -> u128 {
        self.sn
    }

    pub fn said(&self) -> &Primitive {
        &self.said
    }

    /// The type of the latest accepted event.
    pub fn ilk(&self) -> Ilk {
        self.ilk
    }

    pub fn keys(&self) -> &[Primitive] {
        &self.keys
    }

    pub fn key_threshold(&self) -> &Threshold {
        &self.key_threshold
    }

    pub fn next_digests(&self) -> &[Primitive] {
        &self.next_digests
    }

    pub fn next_threshold(&self) -> &Threshold {
        &self.next_threshold
    }

    pub fn witnesses(&self) -> &[Primitive] {
        &self.witnesses
    }

    pub fn witness_threshold(&self) -> u128 {
        self.witness_threshold
    }

    pub fn establishment_only(&self) -> bool {
        self.establishment_only
    }

    pub fn delegator(&self) -> Option<&Primitive> {
        self.delegator.as_ref()
    }

    /// The keys that signed the latest accepted event, one slot per index.
    pub fn signers(&self) -> &[Slot] {
        &self.signers
    }

    /// The seals the latest accepted event anchors.
    pub fn seals(&self) -> &[Seal] {
        &self.seals
    }

    fn advance(&self, message: &Message) -> Result<Self, Verdict> {
        let event = message.event();
        match event.ilk() {
            Ilk::Interaction => {
                if self.establishment_only {
                    return Err(refused("an interaction event in an establishment-only KEL"));
                }
                let signed = signed(
                    message,
                    &self.keys,
                    &self.key_threshold,
                    &self.witnesses,
                    |_, _| None,
                )?;
                Ok(Self {
                    sn: event.sn(),
                    said: event.said().clone(),
                    ilk: event.ilk(),
                    signers: signed.slots,
                    seals: event.seals().to_vec(),
                    ..self.clone()
                })
            }
            Ilk::Rotation | Ilk::DelegatedRotation => {
                // keripy's rule: a delegated AID rotates by `drt` alone; a `drt` of an AID nothing
                // delegates is a rotation, approved by nobody.
                if self.delegator.is_some() && !event.ilk().is_delegated() {
                    return Err(refused("a plain rotation of a delegated AID"));
                }
                if !event.traits().is_empty() {
                    return Err(Refusal::Unsupported("a trait in a rotation".to_owned()).into());
                }
                let (key_threshold, next_threshold) = keys_and_next(event)?;
                let witnesses = rotated(&self.witnesses, event.cuts(), event.adds())?;
                let witness_threshold = event.witness_threshold().unwrap_or(0);
                bounded(witness_threshold, &witnesses)?;
                let signed = signed(
                    message,
                    event.keys(),
                    &key_threshold,
                    &witnesses,
                    |index, ondex| self.exposes(event.keys(), index, ondex),
                )?;
                if !self.next_threshold.met_by(&signed.exposed()) {
                    return Err(Verdict::AwaitingSignatures);
                }
                Ok(Self {
                    sn: event.sn(),
                    said: event.said().clone(),
                    ilk: event.ilk(),
                    keys: event.keys().to_vec(),
                    key_threshold,
                    next_digests: event.next_digests().to_vec(),
                    next_threshold,
                    witnesses,
                    witness_threshold,
                    signers: signed.slots,
                    seals: event.seals().to_vec(),
                    ..self.clone()
                })
            }
            _ => Err(refused("an inception of an AID already incepted")),
        }
    }

    /// The prior next-key slot `ondex` when the key at `index` is the one committed there.
    fn exposes(&self, keys: &[Primitive], index: u32, ondex: u32) -> Option<u32> {
        let key = keys.get(usize::try_from(index).ok()?)?;
        let committed = self.next_digests.get(usize::try_from(ondex).ok()?)?;
        (committed.code() == "E"
            && committed.raw() == blake3::hash(key.to_text().as_bytes()).as_bytes())
        .then_some(ondex)
    }
}

/// The verdict on an event at a position already taken, or ahead of the next one.
fn position(
    state: Option<&KeyState>,
    message: &Message,
    accepted: &[Primitive],
) -> Option<Verdict> {
    let event = message.event();
    let next = state.map_or(0, |s| s.sn + 1);
    if event.sn() > next {
        return Some(Verdict::AwaitingPrior { sn: next });
    }
    if event.sn() == next {
        return None;
    }
    let taken = usize::try_from(event.sn())
        .ok()
        .and_then(|sn| accepted.get(sn));
    match taken {
        Some(taken) if taken == event.said() => Some(Verdict::Duplicate),
        Some(taken) => Some(Verdict::LikelyDuplicitous {
            accepted: taken.clone(),
            rival: Box::new(message.clone()),
        }),
        None => Some(refused(
            "a position taken by an event the caller did not give",
        )),
    }
}

fn incept(message: &Message) -> Result<KeyState, Verdict> {
    let event = message.event();
    let establishment_only = event
        .traits()
        .iter()
        .try_fold(false, |_, t| match t.as_str() {
            "EO" => Ok(true),
            other => Err(Refusal::Unsupported(alloc::format!("the trait {other}"))),
        })?;
    let (key_threshold, next_threshold) = keys_and_next(event)?;
    let witnesses = event.witnesses().to_vec();
    if texts(&witnesses).len() != witnesses.len() {
        return Err(refused("a witness listed twice"));
    }
    let witness_threshold = event.witness_threshold().unwrap_or(0);
    bounded(witness_threshold, &witnesses)?;
    let signed = signed(message, event.keys(), &key_threshold, &witnesses, |_, _| {
        None
    })?;
    Ok(KeyState {
        prefix: event.prefix().clone(),
        sn: 0,
        said: event.said().clone(),
        ilk: event.ilk(),
        keys: event.keys().to_vec(),
        key_threshold,
        next_digests: event.next_digests().to_vec(),
        next_threshold,
        witnesses,
        witness_threshold,
        establishment_only,
        delegator: event.delegator().cloned(),
        signers: signed.slots,
        seals: event.seals().to_vec(),
    })
}

/// The thresholds of an establishment event's keys and next-key digests, each list holding only
/// primitives of its kind, as keripy's `Verfer` and `Diger` take it before any signature.
fn keys_and_next(event: &Event) -> Result<(Threshold, Threshold), Verdict> {
    let of_kind = |items: &[Primitive], codes: &[&str], why: &str| {
        if items.iter().all(|item| codes.contains(&item.code())) {
            Ok(())
        } else {
            Err(refused(why))
        }
    };
    of_kind(event.keys(), &KEYS, "a key list holding no key")?;
    let key_threshold = established(event.key_threshold(), event.keys())?;
    of_kind(
        event.next_digests(),
        &DIGESTS,
        "a next-key digest that is no digest",
    )?;
    let next_threshold = established(event.next_threshold(), event.next_digests())?;
    Ok((key_threshold, next_threshold))
}

/// A threshold an establishment event sets, weighing no more keys than it lists.
fn established(threshold: Option<&Threshold>, items: &[Primitive]) -> Result<Threshold, Verdict> {
    let threshold =
        threshold.ok_or_else(|| refused("an establishment event without a threshold"))?;
    let weighs = match threshold {
        Threshold::Count(n) => *n,
        Threshold::Weighted(_) => threshold
            .size()
            .and_then(|s| u128::try_from(s).ok())
            .unwrap_or(u128::MAX),
    };
    if u128::try_from(items.len()).is_ok_and(|n| weighs > n) {
        return Err(refused("a threshold over more keys than listed"));
    }
    Ok(threshold.clone())
}

/// A witness threshold is 0 for no witness, and from 1 to the number of witnesses otherwise.
fn bounded(threshold: u128, witnesses: &[Primitive]) -> Result<(), Verdict> {
    let count = u128::try_from(witnesses.len()).unwrap_or(u128::MAX);
    let fits = if witnesses.is_empty() {
        threshold == 0
    } else {
        (1..=count).contains(&threshold)
    };
    if fits {
        Ok(())
    } else {
        Err(refused("a witness threshold outside its list"))
    }
}

/// The witness list after a rotation: the prior list without its cuts, then its adds.
fn rotated(
    prior: &[Primitive],
    cuts: &[Primitive],
    adds: &[Primitive],
) -> Result<Vec<Primitive>, Verdict> {
    let (listed, cut, added) = (texts(prior), texts(cuts), texts(adds));
    if cut.len() != cuts.len() || added.len() != adds.len() {
        return Err(refused("a witness cut or added twice"));
    }
    if !cut.is_subset(&listed) {
        return Err(refused("a cut of a witness not listed"));
    }
    if !added.is_disjoint(&cut) || !added.is_disjoint(&listed) {
        return Err(refused("an add of a witness listed or cut"));
    }
    Ok(prior
        .iter()
        .filter(|w| !cut.contains(w.to_text()))
        .chain(adds)
        .cloned()
        .collect())
}

/// The texts of `items`: a KEL's sender sets how many it lists, so they are searched as a set.
fn texts(items: &[Primitive]) -> BTreeSet<&str> {
    items.iter().map(Primitive::to_text).collect()
}

/// The keys whose signatures verify, one slot each in the order the signatures came, and every
/// prior next-key slot each of them exposes.
#[derive(Default)]
struct Signed {
    slots: Vec<Slot>,
    places: BTreeMap<u32, usize>,
    exposures: BTreeSet<(u32, u32)>,
}

impl Signed {
    /// Counts a signature that verifies: a copy, or the same signature under another code, adds
    /// no slot.
    fn count(&mut self, index: u32, exposed: Option<u32>) {
        self.exposures.extend(exposed.map(|o| (index, o)));
        let place = *self.places.entry(index).or_insert(self.slots.len());
        match self.slots.get_mut(place) {
            Some(slot) => slot.exposed = slot.exposed.or(exposed),
            None => self.slots.push(Slot { index, exposed }),
        }
    }

    fn indices(&self) -> Vec<usize> {
        positions(self.places.keys())
    }

    /// The prior next-key slots exposed.
    fn exposed(&self) -> Vec<usize> {
        positions(self.exposures.iter().map(|(_, slot)| slot))
    }
}

fn positions<'i>(indices: impl IntoIterator<Item = &'i u32>) -> Vec<usize> {
    indices
        .into_iter()
        .filter_map(|&index| usize::try_from(index).ok())
        .collect()
}

/// The keys whose signatures verify, once they meet `threshold`; `exposes` answers the prior
/// next-key slot a key's index and the one its signature claims expose. A witness whose prefix
/// is no key refuses the event once a signature verifies, where keripy refuses it.
fn signed(
    message: &Message,
    keys: &[Primitive],
    threshold: &Threshold,
    witnesses: &[Primitive],
    exposes: impl Fn(u32, u32) -> Option<u32>,
) -> Result<Signed, Verdict> {
    let text = message.event().text().as_bytes();
    let signed = message
        .signatures()
        .iter()
        .fold(Signed::default(), |mut signed, s| {
            let index = s.index();
            let slot = || s.ondex().and_then(|ondex| exposes(index, ondex));
            // Each verification hashes the whole text, so a signature that could add nothing is
            // not verified. Only one that verified rules another out, and only for the slots it
            // exposed: a relay may put a bad copy first, or one that names no prior slot.
            let adds = !signed.places.contains_key(&index)
                || slot().is_some_and(|slot| !signed.exposures.contains(&(index, slot)));
            if adds && key_at(keys, s).is_some_and(|key| signature::indexed_verifies(key, text, s))
            {
                signed.count(index, slot());
            }
            signed
        });
    if signed.slots.is_empty() {
        return Err(refused("no signature that verifies"));
    }
    if !witnesses.iter().all(|w| KEYS.contains(&w.code())) {
        return Err(refused("a witness whose prefix is no key"));
    }
    if !threshold.met_by(&signed.indices()) {
        return Err(Verdict::AwaitingSignatures);
    }
    Ok(signed)
}

fn key_at<'k>(keys: &'k [Primitive], signature: &IndexedSignature) -> Option<&'k Primitive> {
    keys.get(usize::try_from(signature.index()).ok()?)
}

/// Whether at least `threshold` witnesses of the list `counted` receipted the event of `message`,
/// by an indexed signature into the list `indexed` or by a receipt couple. The 2 lists are one for
/// the event's own receipts, and differ for a rule over another list, such as the previous one.
pub fn receipted(
    message: &Message,
    indexed: &[Primitive],
    counted: &[Primitive],
    threshold: u128,
) -> bool {
    let Ok(needed) = usize::try_from(threshold) else {
        return false;
    };
    let text = message.event().text().as_bytes();
    let counted = texts(counted);
    let signatures = message
        .witness_signatures()
        .iter()
        .filter_map(|s| key_at(indexed, s).map(|w| (w, Receipt::Indexed(s))));
    let couples = message
        .receipts()
        .iter()
        .map(|(w, s)| (w, Receipt::Couple(s)));
    // A witness counts once under however many codes its receipt comes; keripy counts each code.
    // Neither a second receipt of one nor any past the threshold is verified.
    let mut receiptors = BTreeSet::new();
    signatures
        .chain(couples)
        .filter(|(witness, receipt)| {
            let name = witness.to_text();
            counted.contains(name)
                && !receiptors.contains(name)
                && receipt.verifies(witness, text)
                && receiptors.insert(name)
        })
        .take(needed)
        .count()
        == needed
}

/// The 2 forms a witness's receipt comes in.
enum Receipt<'m> {
    Indexed(&'m IndexedSignature),
    Couple(&'m Primitive),
}

impl Receipt<'_> {
    fn verifies(&self, witness: &Primitive, text: &[u8]) -> bool {
        match self {
            Self::Indexed(s) => signature::indexed_verifies(witness, text, s),
            Self::Couple(s) => signature::plain_verifies(witness, text, s),
        }
    }
}

/// The delegator's accepted events anchor a key event seal of `event`, whichever event a seal
/// source couple names: the couple refers to the approval and approves nothing.
fn approved(event: &Event, delegator: &Primitive, events: &[Event]) -> Result<(), Verdict> {
    let seal = Seal::Event {
        prefix: event.prefix().clone(),
        sn: event.sn(),
        said: event.said().clone(),
    };
    events
        .iter()
        .any(|e| e.prefix() == delegator && e.seals().contains(&seal))
        .then_some(())
        .ok_or_else(|| Verdict::AwaitingDelegator {
            delegator: delegator.clone(),
        })
}

fn refused(why: &str) -> Verdict {
    Verdict::Refused(Refusal::Invalid(String::from(why)))
}

/// The key state a KEL's messages fold to, each accepted in turn as by [`Validator::Remote`], with
/// the accepted events' SAIDs; the first message that is not accepted stops the fold with its
/// verdict. A message given by value is dropped before the next one is taken. A controller or a
/// witness folds its KEL through [`KeyState::accept`], each event checked as it was.
pub fn fold<M: Borrow<Message>>(
    messages: impl IntoIterator<Item = M>,
    delegator: &[Event],
) -> Result<(KeyState, Vec<Primitive>), Verdict> {
    let (state, accepted) = messages.into_iter().try_fold(
        (None::<KeyState>, Vec::new()),
        |(state, mut accepted), message| {
            let message = message.borrow();
            let context = Context {
                accepted: &accepted,
                delegator,
                validator: Validator::Remote,
            };
            let next = KeyState::accept(state.as_ref(), message, context)?;
            accepted.push(message.event().said().clone());
            Ok::<_, Verdict>((Some(next), accepted))
        },
    )?;
    state
        .map(|s| (s, accepted))
        .ok_or_else(|| Verdict::Refused(Refusal::Invalid("an empty KEL".to_owned())))
}

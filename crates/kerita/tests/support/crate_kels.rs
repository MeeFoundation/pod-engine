//! The KELs the crate writes for keripy to fold: an identity on P-256 keys — establishment only,
//! weights that change between a rotation's current and next keys, a dual-indexed partial
//! rotation, a digest seal in every establishment event, a change of witnesses with the cut
//! witness's receipt as a couple — with the steps keripy must hold back; a delegation an
//! establishment-only delegator approves with rotations; then one KEL for each rule of the key
//! state that refuses an event, the refused event beside one keripy accepts; one KEL for each
//! deviation from keripy the conformance spec lists, the deviating event last; an identity that
//! moves from a P-256 key to ML-DSA-65 keys; and one whose keys and witnesses are ML-DSA-65 keys
//! alone. Seeds are fixed and signing is deterministic, ECDSA's and ML-DSA's too, so the bytes
//! are the same on every run.
// Each test binary uses part of this module.
#![allow(dead_code)]

use ed25519_dalek::Signer as _;
use kerita::event::{Draft, Event, Ilk, Seal};
use kerita::message::{Message, SourceSeal};
use kerita::primitive::{IndexedSignature, Primitive, Refusal};
use kerita::threshold::{Threshold, Weight};
use kerita_cesr::count;
use ml_dsa::{Keypair as _, MlDsa65, SigningKey};

pub struct Case {
    pub name: &'static str,
    /// Where and why the case departs from keripy on purpose, as its vector says.
    pub why: Option<&'static str>,
    pub steps: Vec<Step>,
}

pub enum Step {
    Built(Box<Message>),
    /// The text of a message the crate does not build: keripy refuses its event as it reads it,
    /// or its signature verifies under no key the event lists.
    Forged(String),
}

impl Step {
    pub fn text(&self) -> Result<String, Refusal> {
        match self {
            Self::Built(message) => message.to_text(),
            Self::Forged(text) => Ok(text.clone()),
        }
    }

    pub fn message(self) -> Option<Message> {
        match self {
            Self::Built(message) => Some(*message),
            Self::Forged(_) => None,
        }
    }
}

fn built(messages: Vec<Message>) -> Vec<Step> {
    messages
        .into_iter()
        .map(|m| Step::Built(Box::new(m)))
        .collect()
}

enum Key {
    P256(p256::ecdsa::SigningKey),
    MlDsa65(Box<SigningKey<MlDsa65>>),
}

impl Key {
    /// The P-256 key of a name.
    fn new(name: &str) -> Result<Self, Refusal> {
        let seed = blake3::hash(name.as_bytes());
        p256::ecdsa::SigningKey::from_slice(seed.as_bytes())
            .map(Self::P256)
            .map_err(|e| Refusal::Malformed(e.to_string()))
    }

    fn mldsa65(name: &str) -> Self {
        let seed: [u8; 32] = blake3::hash(name.as_bytes()).into();
        Self::MlDsa65(Box::new(SigningKey::from_seed(&seed.into())))
    }

    fn public(&self) -> Result<Primitive, Refusal> {
        self.coded(match self {
            Self::P256(_) => "1AAJ",
            Self::MlDsa65(_) => "2AAE",
        })
    }

    /// The key under `code`: a P-256 key is `1AAJ` transferable, `1AAI` not, an ML-DSA-65 one
    /// `2AAE` and `2AAD`.
    fn coded(&self, code: &str) -> Result<Primitive, Refusal> {
        match self {
            Self::P256(key) => {
                Primitive::new(code, key.verifying_key().to_sec1_point(true).as_bytes())
            }
            Self::MlDsa65(key) => Primitive::new(code, &key.verifying_key().encode()),
        }
    }

    fn sign(&self, text: &str) -> Result<Vec<u8>, Refusal> {
        match self {
            Self::P256(key) => {
                let signature: p256::ecdsa::Signature = key.sign(text.as_bytes());
                Ok(signature.to_bytes().to_vec())
            }
            Self::MlDsa65(key) => key
                .expanded_key()
                .sign_deterministic(text.as_bytes(), &[])
                .map(|signature| signature.encode().to_vec())
                .map_err(|e| Refusal::Malformed(e.to_string())),
        }
    }

    fn digest(&self) -> Result<Primitive, Refusal> {
        Primitive::new(
            "E",
            blake3::hash(self.public()?.to_text().as_bytes()).as_bytes(),
        )
    }
}

struct Witness(ed25519_dalek::SigningKey);

impl Witness {
    fn new(name: &str) -> Self {
        Self(ed25519_dalek::SigningKey::from_bytes(
            blake3::hash(name.as_bytes()).as_bytes(),
        ))
    }

    fn prefix(&self) -> Result<Primitive, Refusal> {
        Primitive::new("B", self.0.verifying_key().as_bytes())
    }

    fn receipt(&self, event: &Event, index: u32) -> Result<IndexedSignature, Refusal> {
        let signature = self.0.sign(event.text().as_bytes());
        IndexedSignature::new(&self.prefix()?, index, Some(index), &signature.to_bytes())
    }

    /// The receipt as a couple: the witness's prefix and its signature, indexed into no list.
    fn couple(&self, event: &Event) -> Result<(Primitive, Primitive), Refusal> {
        let signature = self.0.sign(event.text().as_bytes());
        Ok((self.prefix()?, Primitive::new("0B", &signature.to_bytes())?))
    }
}

fn keys(name: &str, count: usize) -> Result<Vec<Key>, Refusal> {
    (0..count)
        .map(|n| Key::new(&format!("{name}-{n}")))
        .collect()
}

fn weights(fractions: &[(u64, u64)]) -> Result<Threshold, Refusal> {
    let clause = fractions
        .iter()
        .map(|&(n, d)| Weight::new(n, d))
        .collect::<Result<_, _>>()?;
    Threshold::weighted(vec![clause])
}

fn signed(event: &Event, signers: &[(&Key, u32, Option<u32>)]) -> Result<Message, Refusal> {
    signers.iter().try_fold(
        Message::new(event.clone()),
        |message, (key, index, ondex)| {
            let public = key.public()?;
            let indexed = IndexedSignature::new(&public, *index, *ondex, &key.sign(event.text())?)?;
            message.signed(&public, indexed)
        },
    )
}

fn device(name: &str, delegator: &Primitive) -> Result<(Event, Key), Refusal> {
    let [first, next]: [Key; 2] = keys(name, 2)?
        .try_into()
        .map_err(|_| Refusal::Malformed("two keys".to_owned()))?;
    let dip = Event::build(
        Ilk::DelegatedInception,
        Draft {
            key_threshold: Some(Threshold::Count(1)),
            keys: vec![first.public()?],
            next_threshold: Some(Threshold::Count(1)),
            next_digests: vec![next.digest()?],
            delegator: Some(delegator.clone()),
            ..Draft::default()
        },
    )?;
    Ok((dip, first))
}

fn seal(event: &Event) -> Seal {
    Seal::Event {
        prefix: event.prefix().clone(),
        sn: event.sn(),
        said: event.said().clone(),
    }
}

fn source(event: &Event) -> SourceSeal {
    SourceSeal {
        sn: event.sn(),
        said: event.said().clone(),
    }
}

/// Key `n` of a list the case builds with enough keys.
fn at(keys: &[Key], n: usize) -> Result<&Key, Refusal> {
    keys.get(n)
        .ok_or_else(|| Refusal::Malformed(format!("no key {n}")))
}

/// A digest seal of some data, as each establishment event of the identity anchors one.
fn anchored(n: u8) -> Result<Seal, Refusal> {
    let data = format!("anchored data {n}");
    Ok(Seal::Digest(Primitive::new(
        "E",
        blake3::hash(data.as_bytes()).as_bytes(),
    )?))
}

/// `message` with the indexed receipts of `witnesses`, each at its place in the list the event
/// falls under.
fn receipted(message: Message, witnesses: &[(&Witness, u32)]) -> Result<Message, Refusal> {
    witnesses.iter().try_fold(message, |m, (w, index)| {
        let receipt = w.receipt(m.event(), *index)?;
        Ok(m.witnessed(receipt))
    })
}

#[allow(
    clippy::too_many_lines,
    reason = "one KEL, step by step, reads best whole"
)]
fn identity() -> Result<Case, Refusal> {
    let phone = keys("phone", 5)?;
    let laptop = keys("laptop", 3)?;
    let paper = Key::new("paper")?;
    let [w0, w1, w2, w3] = ["witness-0", "witness-1", "witness-2", "witness-3"].map(Witness::new);
    let listed = vec![w0.prefix()?, w1.prefix()?, w2.prefix()?];

    let icp = Event::build(
        Ilk::Inception,
        Draft {
            key_threshold: Some(weights(&[(1, 1)])?),
            keys: vec![at(&phone, 0)?.public()?],
            next_threshold: Some(weights(&[(1, 1), (1, 1)])?),
            next_digests: vec![at(&phone, 1)?.digest()?, paper.digest()?],
            witness_threshold: 2,
            witnesses: listed,
            traits: vec!["EO".to_owned()],
            seals: vec![anchored(0)?],
            ..Draft::default()
        },
    )?;
    let identity = icp.prefix().clone();
    let rotation = |sn: u128, prior: &Event, draft: Draft| {
        Event::build(
            Ilk::Rotation,
            Draft {
                prefix: Some(identity.clone()),
                sn,
                prior: Some(prior.said().clone()),
                witness_threshold: 2,
                ..draft
            },
        )
    };
    // The phone, committed at weight 1, signs alone, and commits to weights of 1/2.
    let rot1 = rotation(
        1,
        &icp,
        Draft {
            key_threshold: Some(weights(&[(1, 1)])?),
            keys: vec![at(&phone, 1)?.public()?],
            next_threshold: Some(weights(&[(1, 2), (1, 2), (1, 1)])?),
            next_digests: vec![
                at(&phone, 2)?.digest()?,
                at(&laptop, 0)?.digest()?,
                paper.digest()?,
            ],
            seals: vec![anchored(1)?],
            ..Draft::default()
        },
    )?;
    let rot2 = rotation(
        2,
        &rot1,
        Draft {
            key_threshold: Some(weights(&[(1, 2), (1, 2)])?),
            keys: vec![at(&laptop, 0)?.public()?, at(&phone, 2)?.public()?],
            next_threshold: Some(weights(&[(1, 2), (1, 2), (1, 1)])?),
            next_digests: vec![
                at(&laptop, 1)?.digest()?,
                at(&phone, 3)?.digest()?,
                paper.digest()?,
            ],
            seals: vec![anchored(2)?],
            ..Draft::default()
        },
    )?;
    // Witness 0 is cut and witness 3 added: the list rotation 3 sets is witnesses 1, 2 and 3.
    let rot3 = rotation(
        3,
        &rot2,
        Draft {
            key_threshold: Some(weights(&[(1, 2), (1, 2)])?),
            keys: vec![at(&laptop, 1)?.public()?, at(&phone, 3)?.public()?],
            next_threshold: Some(weights(&[(1, 2), (1, 2), (1, 1)])?),
            next_digests: vec![
                at(&laptop, 2)?.digest()?,
                at(&phone, 4)?.digest()?,
                paper.digest()?,
            ],
            cuts: vec![w0.prefix()?],
            adds: vec![w3.prefix()?],
            seals: vec![anchored(3)?],
            ..Draft::default()
        },
    )?;

    let old = [(&w0, 0), (&w1, 1)];
    // Laptop and phone sign at prior-next slots 1 and 0, current 0 and 1.
    let laptop_and_phone = [(at(&laptop, 0)?, 0, Some(1)), (at(&phone, 2)?, 1, Some(0))];
    let rot3_signers = [(at(&laptop, 1)?, 0, Some(0)), (at(&phone, 3)?, 1, Some(1))];
    let (cut, cut_signature) = w0.couple(&rot3)?;
    Ok(Case {
        name: "identity",
        why: None,
        steps: built(vec![
            receipted(signed(&icp, &[(at(&phone, 0)?, 0, Some(0))])?, &old)?,
            receipted(signed(&rot1, &[(at(&phone, 1)?, 0, Some(0))])?, &old)?,
            // One signer short: the laptop alone exposes 1/2 of the prior next threshold.
            receipted(signed(&rot2, &laptop_and_phone[..1])?, &old)?,
            receipted(signed(&rot2, &laptop_and_phone)?, &old)?,
            // The receipt of the witness rotation 3 cuts counts for nothing.
            signed(&rot3, &rot3_signers)?.receipted(cut.clone(), cut_signature.clone()),
            receipted(signed(&rot3, &rot3_signers)?, &[(&w1, 0), (&w3, 2)])?
                .receipted(cut, cut_signature),
        ]),
    })
}

/// An establishment-only delegator whose rotations 1 and 2 each approve the inception of an AID
/// it delegates by a key event seal, each delegate naming its approval by a seal source couple.
fn delegation() -> Result<Case, Refusal> {
    let keys = keys("erin", 4)?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        traits: vec!["EO".to_owned()],
        ..d
    })?;
    let (first, first_key) = device("delegate-0", icp.prefix())?;
    let (second, second_key) = device("delegate-1", icp.prefix())?;
    let rot1 = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| {
        Draft {
            seals: vec![seal(&first)],
            ..d
        }
    })?;
    let rot2 = rotated(Ilk::Rotation, &rot1, at(&keys, 2)?, at(&keys, 3)?, |d| {
        Draft {
            seals: vec![seal(&second)],
            ..d
        }
    })?;
    Ok(Case {
        name: "delegation",
        why: None,
        steps: built(vec![
            signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?,
            signed(&rot1, &[(at(&keys, 1)?, 0, Some(0))])?,
            signed(&first, &[(&first_key, 0, Some(0))])?.sourced(source(&rot1)),
            signed(&rot2, &[(at(&keys, 2)?, 0, Some(0))])?,
            signed(&second, &[(&second_key, 0, Some(0))])?.sourced(source(&rot2)),
        ]),
    })
}

/// A delegated rotation waits until an event of its delegator approves it by a key event seal, and
/// the same message is accepted after that event. The seal that approved the AID's inception
/// approves no rotation of it.
fn delegated_rotation() -> Result<Case, Refusal> {
    let delegator = keys("rotating-delegator", 2)?;
    // `device` incepts an AID on the first 2 of the keys its name gives.
    let delegate = keys("rotating-delegate", 3)?;
    let icp = incepted(at(&delegator, 0)?, at(&delegator, 1)?, |d| d)?;
    let (dip, _) = device("rotating-delegate", icp.prefix())?;
    let first = anchoring(&icp, vec![seal(&dip)])?;
    let drt = rotated(
        Ilk::DelegatedRotation,
        &dip,
        at(&delegate, 1)?,
        at(&delegate, 2)?,
        |d| d,
    )?;
    let second = anchoring(&first, vec![seal(&drt)])?;
    let rotation = signed(&drt, &[(at(&delegate, 1)?, 0, Some(0))])?.sourced(source(&second));
    Ok(Case {
        name: "delegated-rotation",
        why: None,
        steps: built(vec![
            signed(&icp, &[(at(&delegator, 0)?, 0, Some(0))])?,
            signed(&first, &[(at(&delegator, 0)?, 0, None)])?,
            signed(&dip, &[(at(&delegate, 0)?, 0, Some(0))])?.sourced(source(&first)),
            rotation.clone(),
            signed(&second, &[(at(&delegator, 0)?, 0, None)])?,
            rotation,
        ]),
    })
}

/// A delegated inception without a seal source couple, given once the rotation approving it is
/// accepted: the crate finds the approval among its delegator's events and accepts it, keripy
/// holds it back until its escrow pass.
fn unsourced_delegation() -> Result<Case, Refusal> {
    let keys = keys("unsourced", 3)?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        traits: vec!["EO".to_owned()],
        ..d
    })?;
    let (dip, dip_key) = device("unsourced-delegate", icp.prefix())?;
    let rot1 = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| {
        Draft {
            seals: vec![seal(&dip)],
            ..d
        }
    })?;
    Ok(Case {
        name: "unsourced-delegation",
        why: Some(
            "step 2: unsourced delegation: the crate accepts a delegated event without a seal \
             source couple once an accepted event of its delegator approves it, as the KERI \
             specification makes the seal in the delegator's KEL the approval and a source \
             couple a reference to it; keripy holds the event back until its escrow pass",
        ),
        steps: built(vec![
            signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?,
            signed(&rot1, &[(at(&keys, 1)?, 0, Some(0))])?,
            signed(&dip, &[(&dip_key, 0, Some(0))])?,
        ]),
    })
}

/// An inception of `key` alone, committing to `next`, with what `change` sets on top.
fn incepted(key: &Key, next: &Key, change: impl FnOnce(Draft) -> Draft) -> Result<Event, Refusal> {
    Event::build(
        Ilk::Inception,
        change(Draft {
            key_threshold: Some(Threshold::Count(1)),
            keys: vec![key.public()?],
            next_threshold: Some(Threshold::Count(1)),
            next_digests: vec![next.digest()?],
            ..Draft::default()
        }),
    )
}

/// A rotation of `prior`'s AID to `key`, committing to `next`, with what `change` sets on top.
fn rotated(
    ilk: Ilk,
    prior: &Event,
    key: &Key,
    next: &Key,
    change: impl FnOnce(Draft) -> Draft,
) -> Result<Event, Refusal> {
    Event::build(
        ilk,
        change(Draft {
            prefix: Some(prior.prefix().clone()),
            sn: prior.sn() + 1,
            prior: Some(prior.said().clone()),
            key_threshold: Some(Threshold::Count(1)),
            keys: vec![key.public()?],
            next_threshold: Some(Threshold::Count(1)),
            next_digests: vec![next.digest()?],
            ..Draft::default()
        }),
    )
}

/// The interaction event after `prior` in its KEL, anchoring `seals`.
fn anchoring(prior: &Event, seals: Vec<Seal>) -> Result<Event, Refusal> {
    Event::build(
        Ilk::Interaction,
        Draft {
            prefix: Some(prior.prefix().clone()),
            sn: prior.sn() + 1,
            prior: Some(prior.said().clone()),
            seals,
            ..Draft::default()
        },
    )
}

/// `text` with `from`, found at `at`, replaced by `to`.
fn spliced(text: &str, at: usize, from: &str, to: &str) -> String {
    let (head, tail) = text.split_at_checked(at).unwrap_or((text, ""));
    format!("{head}{to}{}", tail.strip_prefix(from).unwrap_or(tail))
}

/// A message whose event keripy refuses as it reads it: `twin`, which the crate builds, with
/// `edit` applied to its body, its count code and SAID taken again, signed by `signers`.
fn forged(
    twin: &Event,
    edit: impl FnOnce(&str) -> String,
    signers: &[(&Key, u32, Option<u32>)],
) -> Result<Step, Refusal> {
    let (_, header) = count::read(twin.text())?;
    let body = edit(twin.text().get(header..).unwrap_or_default());
    let text = format!("{}{body}", count::write("-F", body.len() / 4)?);
    let said = twin.said().to_text();
    let at = text
        .find(said)
        .ok_or_else(|| Refusal::Malformed("a twin's SAID edited away".to_owned()))?;
    let dummied = spliced(&text, at, said, &"#".repeat(said.len()));
    let digest = Primitive::new("E", blake3::hash(dummied.as_bytes()).as_bytes())?;
    let text = spliced(&text, at, said, digest.to_text());
    let message = signers.iter().try_fold(
        Message::new(twin.clone()),
        |message, (key, index, ondex)| {
            let indexed = IndexedSignature::new(&key.public()?, *index, *ondex, &key.sign(&text)?)?;
            Ok::<_, Refusal>(message.with_signature(indexed))
        },
    )?;
    let attached = message.to_text()?;
    Ok(Step::Forged(format!(
        "{text}{}",
        attached.get(twin.text().len()..).unwrap_or_default()
    )))
}

/// A basic prefix is its inception's one key: another key under it is refused, and the key's own
/// inception accepted.
fn basic_prefix() -> Result<Case, Refusal> {
    let keys = keys("basic", 4)?;
    let prefix = at(&keys, 0)?.public()?;
    let other = at(&keys, 2)?.public()?;
    let twin = incepted(at(&keys, 2)?, at(&keys, 3)?, |d| Draft {
        prefix: Some(other.clone()),
        ..d
    })?;
    let own = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        prefix: Some(prefix.clone()),
        ..d
    })?;
    Ok(Case {
        name: "basic-prefix",
        why: None,
        steps: vec![
            forged(
                &twin,
                |body| body.replacen(other.to_text(), prefix.to_text(), 1),
                &[(at(&keys, 2)?, 0, Some(0))],
            )?,
            Step::Built(Box::new(signed(&own, &[(at(&keys, 0)?, 0, Some(0))])?)),
        ],
    })
}

/// A non-transferable AID commits to no next key: one that does is refused, one that does not is
/// accepted, and a rotation of it is refused.
fn non_transferable() -> Result<Case, Refusal> {
    let keys = keys("non-transferable", 3)?;
    let owner = at(&keys, 0)?;
    let prefix = owner.coded("1AAI")?;
    let transferable = owner.public()?;
    let committing = incepted(owner, at(&keys, 1)?, |d| Draft {
        prefix: Some(transferable.clone()),
        ..d
    })?;
    let icp = incepted(owner, at(&keys, 1)?, |d| Draft {
        prefix: Some(prefix.clone()),
        keys: vec![prefix.clone()],
        next_threshold: Some(Threshold::Count(0)),
        next_digests: vec![],
        ..d
    })?;
    let thief = Key::new("thief")?;
    let rot = rotated(Ilk::Rotation, &icp, &thief, at(&keys, 2)?, |d| Draft {
        prefix: Some(transferable.clone()),
        ..d
    })?;
    Ok(Case {
        name: "non-transferable",
        why: None,
        steps: vec![
            forged(
                &committing,
                |body| body.replace(transferable.to_text(), prefix.to_text()),
                &[(owner, 0, None)],
            )?,
            Step::Built(Box::new(signed(&icp, &[(owner, 0, None)])?)),
            forged(
                &rot,
                |body| body.replacen(transferable.to_text(), prefix.to_text(), 1),
                &[(&thief, 0, None)],
            )?,
        ],
    })
}

/// A rotation names the latest event's SAID as its prior: one naming another is refused, the one
/// naming it accepted.
fn prior_digest() -> Result<Case, Refusal> {
    let keys = keys("prior", 3)?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| d)?;
    let other = at(&keys, 2)?.digest()?;
    let elsewhere = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| {
        Draft {
            prior: Some(other),
            ..d
        }
    })?;
    let rot = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| d)?;
    Ok(Case {
        name: "prior-digest",
        why: None,
        steps: built(vec![
            signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?,
            signed(&elsewhere, &[(at(&keys, 1)?, 0, Some(0))])?,
            signed(&rot, &[(at(&keys, 1)?, 0, Some(0))])?,
        ]),
    })
}

/// A witness list holds no witness twice, a rotation cuts listed witnesses and adds unlisted
/// ones, and the threshold fits the list: each broken is refused, the event keeping them
/// accepted.
fn witness_lists() -> Result<Case, Refusal> {
    let keys = keys("witness-lists", 3)?;
    let one = Witness::new("w-one");
    let (first, second) = (one.prefix()?, Witness::new("w-two").prefix()?);
    let listed = |witnesses: Vec<Primitive>| {
        move |d: Draft| Draft {
            witness_threshold: 1,
            witnesses,
            ..d
        }
    };
    let twice = incepted(
        at(&keys, 0)?,
        at(&keys, 1)?,
        listed(vec![first.clone(), first.clone()]),
    )?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, listed(vec![first.clone()]))?;
    let next = |change: Draft| {
        rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| {
            Draft {
                witness_threshold: change.witness_threshold,
                cuts: change.cuts,
                adds: change.adds,
                ..d
            }
        })
    };
    let cut_unlisted = next(Draft {
        witness_threshold: 1,
        cuts: vec![second],
        ..Draft::default()
    })?;
    let add_listed = next(Draft {
        witness_threshold: 1,
        adds: vec![first],
        ..Draft::default()
    })?;
    let above = next(Draft {
        witness_threshold: 2,
        ..Draft::default()
    })?;
    let rot = next(Draft {
        witness_threshold: 1,
        ..Draft::default()
    })?;
    let rotation = |event: &Event| -> Result<Message, Refusal> {
        Ok(signed(event, &[(at(&keys, 1)?, 0, Some(0))])?.witnessed(one.receipt(event, 0)?))
    };
    Ok(Case {
        name: "witness-lists",
        why: None,
        steps: built(vec![
            signed(&twice, &[(at(&keys, 0)?, 0, Some(0))])?.witnessed(one.receipt(&twice, 0)?),
            signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?.witnessed(one.receipt(&icp, 0)?),
            rotation(&cut_unlisted)?,
            rotation(&add_listed)?,
            rotation(&above)?,
            rotation(&rot)?,
        ]),
    })
}

/// A count threshold weighs no more keys than the event lists: one over 2 keys asking for 3 is
/// refused, one asking for 2 accepted.
fn threshold_over_keys() -> Result<Case, Refusal> {
    let keys = keys("threshold-over", 4)?;
    let listed = vec![at(&keys, 0)?.public()?, at(&keys, 1)?.public()?];
    let two = |n: u128| {
        incepted(at(&keys, 0)?, at(&keys, 2)?, |d| Draft {
            key_threshold: Some(Threshold::Count(n)),
            keys: listed.clone(),
            ..d
        })
    };
    let over = two(3)?;
    let icp = two(2)?;
    let both = |event: &Event| {
        signed(
            event,
            &[(at(&keys, 0)?, 0, Some(0)), (at(&keys, 1)?, 1, None)],
        )
    };
    Ok(Case {
        name: "threshold-over-keys",
        why: None,
        steps: built(vec![both(&over)?, both(&icp)?]),
    })
}

/// A delegated AID rotates by delegated rotations alone: its plain rotation is refused. An AID
/// nothing delegates may rotate by either, as keripy accepts it: its delegated rotation needs no
/// approval.
fn rotation_kind() -> Result<Case, Refusal> {
    let devices = keys("rotation-kind-device", 3)?;
    let keys = keys("rotation-kind", 3)?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| d)?;
    let dip = Event::build(
        Ilk::DelegatedInception,
        Draft {
            key_threshold: Some(Threshold::Count(1)),
            keys: vec![at(&devices, 0)?.public()?],
            next_threshold: Some(Threshold::Count(1)),
            next_digests: vec![at(&devices, 1)?.digest()?],
            delegator: Some(icp.prefix().clone()),
            ..Draft::default()
        },
    )?;
    let approval = Event::build(
        Ilk::Interaction,
        Draft {
            prefix: Some(icp.prefix().clone()),
            sn: 1,
            prior: Some(icp.said().clone()),
            seals: vec![seal(&dip)],
            ..Draft::default()
        },
    )?;
    let plain = rotated(
        Ilk::Rotation,
        &dip,
        at(&devices, 1)?,
        at(&devices, 2)?,
        |d| d,
    )?;
    let drt = rotated(
        Ilk::DelegatedRotation,
        &approval,
        at(&keys, 1)?,
        at(&keys, 2)?,
        |d| d,
    )?;
    Ok(Case {
        name: "rotation-kind",
        why: None,
        steps: built(vec![
            signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?,
            signed(&approval, &[(at(&keys, 0)?, 0, None)])?,
            signed(&dip, &[(at(&devices, 0)?, 0, Some(0))])?.sourced(source(&approval)),
            signed(&plain, &[(at(&devices, 1)?, 0, Some(0))])?,
            signed(&drt, &[(at(&keys, 1)?, 0, Some(0))])?,
        ]),
    })
}

/// A delegated AID is self-addressing: a delegated inception under a basic prefix is refused.
fn delegated_basic_prefix() -> Result<Case, Refusal> {
    let keys = keys("delegated-basic", 3)?;
    let delegator = incepted(at(&keys, 2)?, at(&keys, 1)?, |d| d)?;
    let basic = at(&keys, 0)?.public()?;
    let twin = Event::build(
        Ilk::DelegatedInception,
        Draft {
            key_threshold: Some(Threshold::Count(1)),
            keys: vec![basic.clone()],
            next_threshold: Some(Threshold::Count(1)),
            next_digests: vec![at(&keys, 1)?.digest()?],
            delegator: Some(delegator.prefix().clone()),
            ..Draft::default()
        },
    )?;
    // The twin is self-addressing: its prefix is the second copy of its SAID.
    let said = twin.said().to_text();
    let dip = forged(
        &twin,
        |body| match body.rfind(said) {
            Some(at) => spliced(body, at, said, basic.to_text()),
            None => body.to_owned(),
        },
        &[(at(&keys, 0)?, 0, Some(0))],
    )?;
    Ok(Case {
        name: "delegated-basic-prefix",
        why: None,
        steps: vec![dip],
    })
}

/// An establishment-only KEL takes no interaction event, though its current key signs it.
fn establishment_only() -> Result<Case, Refusal> {
    let keys = keys("establishment-only", 2)?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        traits: vec!["EO".to_owned()],
        ..d
    })?;
    let ixn = Event::build(
        Ilk::Interaction,
        Draft {
            prefix: Some(icp.prefix().clone()),
            sn: 1,
            prior: Some(icp.said().clone()),
            ..Draft::default()
        },
    )?;
    Ok(Case {
        name: "establishment-only",
        why: None,
        steps: built(vec![
            signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?,
            signed(&ixn, &[(at(&keys, 0)?, 0, None)])?,
        ]),
    })
}

/// An inception, and a rotation that follows it — its prior that inception's SAID, signed by the
/// phone's committed next key, receipted by the witness — but names another AID.
pub fn foreign_rotation() -> Result<(Message, Message), Refusal> {
    let phone = keys("foreign-phone", 3)?;
    let paper = keys("foreign-paper", 2)?;
    let witness = Witness::new("foreign-witness");
    let icp = Event::build(
        Ilk::Inception,
        Draft {
            key_threshold: Some(weights(&[(1, 1), (1, 1)])?),
            keys: vec![at(&phone, 0)?.public()?, at(&paper, 0)?.public()?],
            next_threshold: Some(weights(&[(1, 1), (1, 1)])?),
            next_digests: vec![at(&phone, 1)?.digest()?, at(&paper, 1)?.digest()?],
            witness_threshold: 1,
            witnesses: vec![witness.prefix()?],
            traits: vec!["EO".to_owned()],
            ..Draft::default()
        },
    )?;
    let rot = Event::build(
        Ilk::Rotation,
        Draft {
            prefix: Some(at(&paper, 1)?.digest()?),
            sn: 1,
            prior: Some(icp.said().clone()),
            key_threshold: Some(Threshold::Count(1)),
            keys: vec![at(&phone, 1)?.public()?],
            next_threshold: Some(Threshold::Count(1)),
            next_digests: vec![at(&phone, 2)?.digest()?],
            witness_threshold: 1,
            ..Draft::default()
        },
    )?;
    Ok((
        signed(&icp, &[(at(&phone, 0)?, 0, Some(0))])?.witnessed(witness.receipt(&icp, 0)?),
        signed(&rot, &[(at(&phone, 1)?, 0, Some(0))])?.witnessed(witness.receipt(&rot, 0)?),
    ))
}

/// An inception that commits to one key in 2 slots under next threshold 2, and the rotation to
/// that key, which signs it once for each slot.
pub fn committed_twice() -> Result<(Message, Message), Refusal> {
    let keys = keys("committed-twice", 3)?;
    let next = at(&keys, 1)?.digest()?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        next_threshold: Some(Threshold::Count(2)),
        next_digests: vec![next.clone(), next],
        ..d
    })?;
    let rot = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| d)?;
    Ok((
        signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?,
        signed(
            &rot,
            &[(at(&keys, 1)?, 0, Some(0)), (at(&keys, 1)?, 0, Some(1))],
        )?,
    ))
}

/// An event of a delegator that approves a delegated inception, the inception, and an
/// interaction event of the delegated AID, which no event of the delegator approves.
pub fn delegated_interaction() -> Result<(Event, Message, Message), Refusal> {
    let keys = keys("interacting", 2)?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| d)?;
    let (dip, key) = device("interacting-delegate", icp.prefix())?;
    let ixn = anchoring(&dip, vec![anchored(1)?])?;
    Ok((
        anchoring(&icp, vec![seal(&dip)])?,
        signed(&dip, &[(&key, 0, Some(0))])?,
        signed(&ixn, &[(&key, 0, Some(0))])?,
    ))
}

/// `text` when `event`'s text holds it, so that an edit of it cannot miss.
fn held<'a>(event: &Event, text: &'a str) -> Result<&'a str, Refusal> {
    if event.text().contains(text) {
        Ok(text)
    } else {
        Err(Refusal::Malformed(format!(
            "an edit of {text}, which the event does not hold"
        )))
    }
}

/// The anchor list of one key event seal, as the crate writes it with sequence number 0.
fn event_seal_list(prefix: &str, said: &str) -> Result<String, Refusal> {
    let seal = format!("{prefix}MAAA{said}");
    let group = format!("{}{seal}", count::write("-T", seal.len() / 4)?);
    Ok(format!("{}{group}", count::write("-J", group.len() / 4)?))
}

/// `message`'s text with `from` replaced by `to` in its attachments alone.
fn in_attachments(message: &Message, from: &Primitive, to: &Primitive) -> Result<Step, Refusal> {
    let text = message.to_text()?;
    let (event, attachments) = text
        .split_at_checked(message.event().text().len())
        .ok_or_else(|| Refusal::Malformed("a message shorter than its event".to_owned()))?;
    if !attachments.contains(from.to_text()) {
        return Err(Refusal::Malformed(
            "an attachment edit that misses".to_owned(),
        ));
    }
    Ok(Step::Forged(format!(
        "{event}{}",
        attachments.replacen(from.to_text(), to.to_text(), 1)
    )))
}

/// A key list holding a digest is refused, and so is a next-key digest that is a key, both before
/// any signature is checked; the inception that keeps both kinds is accepted.
fn listed_kinds() -> Result<Case, Refusal> {
    let keys = keys("listed-kinds", 3)?;
    let first = at(&keys, 0)?.public()?;
    let digest = at(&keys, 2)?.digest()?;
    let key = at(&keys, 2)?.public()?;
    let key_list = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        keys: vec![first, digest],
        ..d
    })?;
    let next_list = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        next_digests: vec![key],
        ..d
    })?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| d)?;
    let by_first = |event: &Event| signed(event, &[(at(&keys, 0)?, 0, Some(0))]);
    Ok(Case {
        name: "listed-kinds",
        why: None,
        steps: built(vec![
            by_first(&key_list)?,
            by_first(&next_list)?,
            by_first(&icp)?,
        ]),
    })
}

/// A field holding a primitive of another kind is refused as the event is read: a digest seal
/// holding a key, a key event seal whose SAID is a key or whose AID is a number, and a prior
/// digest that is a key. The events that keep the kinds are accepted.
fn field_kinds() -> Result<Case, Refusal> {
    let keys = keys("field-kinds", 3)?;
    // A `B` key is as long as a digest, so swapping one for the other keeps every count.
    let key = Witness::new("field-kinds-key").prefix()?;
    let data = Primitive::new("E", blake3::hash(b"field-kinds data").as_bytes())?;
    let aid = Primitive::new("E", blake3::hash(b"field-kinds aid").as_bytes())?;
    let digest_seal = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        seals: vec![Seal::Digest(data.clone())],
        ..d
    })?;
    let event_seal = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        seals: vec![Seal::Event {
            prefix: aid.clone(),
            sn: 0,
            said: data.clone(),
        }],
        ..d
    })?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| d)?;
    let rot = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| d)?;
    let by_first = [(at(&keys, 0)?, 0, Some(0))];
    let by_second = [(at(&keys, 1)?, 0, Some(0))];
    let sealed = held(&digest_seal, data.to_text())?;
    let seal_said = held(&event_seal, data.to_text())?;
    let seal_list = event_seal_list(aid.to_text(), data.to_text())?;
    let of_a_number = event_seal_list("MAAF", data.to_text())?;
    let seal_list = held(&event_seal, &seal_list)?;
    let prior = held(&rot, icp.said().to_text())?;
    Ok(Case {
        name: "field-kinds",
        why: None,
        steps: vec![
            forged(
                &digest_seal,
                |body| body.replacen(sealed, key.to_text(), 1),
                &by_first,
            )?,
            Step::Built(Box::new(signed(&digest_seal, &by_first)?)),
            forged(
                &event_seal,
                |body| body.replacen(seal_said, key.to_text(), 1),
                &by_first,
            )?,
            forged(
                &event_seal,
                |body| body.replacen(seal_list, &of_a_number, 1),
                &by_first,
            )?,
            Step::Built(Box::new(signed(&event_seal, &by_first)?)),
            Step::Built(Box::new(signed(&icp, &by_first)?)),
            forged(
                &rot,
                |body| body.replacen(prior, key.to_text(), 1),
                &by_second,
            )?,
            Step::Built(Box::new(signed(&rot, &by_second)?)),
        ],
    })
}

/// An attachment holding a primitive of another kind is refused as the message is read: a seal
/// source couple whose SAID is a key, and a receipt couple whose receiptor is a digest. The
/// messages that keep the kinds are accepted.
fn attachment_kinds() -> Result<Case, Refusal> {
    let keys = keys("attachment-kinds", 4)?;
    let key = Witness::new("attachment-kinds-key").prefix()?;
    let digest = Primitive::new("E", blake3::hash(b"attachment-kinds digest").as_bytes())?;
    let delegator = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        traits: vec!["EO".to_owned()],
        ..d
    })?;
    let (dip, dip_key) = device("attachment-kinds-delegate", delegator.prefix())?;
    let rot = rotated(
        Ilk::Rotation,
        &delegator,
        at(&keys, 1)?,
        at(&keys, 2)?,
        |d| Draft {
            seals: vec![seal(&dip)],
            ..d
        },
    )?;
    let sourced = signed(&dip, &[(&dip_key, 0, Some(0))])?.sourced(source(&rot));
    let unwitnessed = incepted(at(&keys, 3)?, at(&keys, 2)?, |d| d)?;
    let (receiptor, signature) = Witness::new("attachment-kinds-receiptor").couple(&unwitnessed)?;
    let receipted = signed(&unwitnessed, &[(at(&keys, 3)?, 0, Some(0))])?
        .receipted(receiptor.clone(), signature);
    Ok(Case {
        name: "attachment-kinds",
        why: None,
        steps: vec![
            Step::Built(Box::new(signed(
                &delegator,
                &[(at(&keys, 0)?, 0, Some(0))],
            )?)),
            Step::Built(Box::new(signed(&rot, &[(at(&keys, 1)?, 0, Some(0))])?)),
            in_attachments(&sourced, rot.said(), &key)?,
            Step::Built(Box::new(sourced)),
            in_attachments(&receipted, &receiptor, &digest)?,
            Step::Built(Box::new(receipted)),
        ],
    })
}

/// A listed witness's receipt couple attached to the event counts toward the witness threshold as
/// its indexed receipt does: both inceptions are accepted, where keripy holds back the one
/// receipted by a couple alone.
fn receipt_couple() -> Result<Case, Refusal> {
    let keys = keys("receipt-couple", 4)?;
    let witness = Witness::new("receipt-couple-witness");
    let listed = vec![witness.prefix()?];
    let witnessed = |key: usize, next: usize| -> Result<Event, Refusal> {
        incepted(at(&keys, key)?, at(&keys, next)?, |d| Draft {
            witness_threshold: 1,
            witnesses: listed.clone(),
            ..d
        })
    };
    let indexed = witnessed(0, 1)?;
    let coupled = witnessed(2, 3)?;
    let (receiptor, signature) = witness.couple(&coupled)?;
    Ok(Case {
        name: "receipt-couple",
        why: Some(
            "step 1: receipt couple: the crate counts a listed witness's receipt couple attached \
             to the event toward the witness threshold, as the KERI specification makes a \
             non-transferable witness's couple its receipt; keripy reads the couples attached to \
             an event only once it accepts the event, and holds back one receipted by couples \
             alone",
        ),
        steps: built(vec![
            signed(&indexed, &[(at(&keys, 0)?, 0, Some(0))])?
                .witnessed(witness.receipt(&indexed, 0)?),
            signed(&coupled, &[(at(&keys, 2)?, 0, Some(0))])?.receipted(receiptor, signature),
        ]),
    })
}

/// `message` with its first signature attached again under a second code: the current-only one
/// when `exposing` is false, the big one exposing the same prior next-key slot when it is true.
fn signed_twice(message: Message, key: &Key, exposing: bool) -> Result<Message, Refusal> {
    let first = message
        .signatures()
        .first()
        .cloned()
        .ok_or_else(|| Refusal::Malformed("no signature to attach twice".to_owned()))?;
    let public = key.public()?;
    let again = if exposing {
        // `new` takes the big code only for a slot other than the index; its soft part is the
        // index in 2 characters, then the slot in 2.
        let elsewhere = IndexedSignature::new(&public, first.index(), Some(1), first.raw())?;
        let text = elsewhere.to_text();
        let (head, slot) = text
            .split_at_checked(4)
            .and_then(|(head, tail)| Some((head, tail.strip_prefix("AB")?)))
            .ok_or_else(|| Refusal::Malformed(format!("{text}: no slot 1 to rewrite")))?;
        IndexedSignature::read(&format!("{head}AA{slot}"))?
    } else {
        IndexedSignature::new(&public, first.index(), None, first.raw())?
    };
    if exposing && (again.ondex() != first.ondex() || again.code() == first.code()) {
        return Err(Refusal::Malformed(format!(
            "{}: not the slot of {} under another code",
            again.to_text(),
            first.to_text()
        )));
    }
    message.signed(&public, again)
}

/// A key counts once toward a count threshold, however many codes its signature comes under: an
/// inception under count 2 signed by both its keys is accepted, one signed by one key under 2
/// codes waits for signatures, where keripy accepts it.
fn key_counted_once() -> Result<Case, Refusal> {
    let keys = keys("key-counted-once", 6)?;
    let two = |first: usize| -> Result<Event, Refusal> {
        let listed = vec![at(&keys, first)?.public()?, at(&keys, first + 1)?.public()?];
        incepted(at(&keys, first)?, at(&keys, first + 2)?, |d| Draft {
            key_threshold: Some(Threshold::Count(2)),
            keys: listed,
            ..d
        })
    };
    let both = two(0)?;
    let one = two(3)?;
    Ok(Case {
        name: "key-counted-once",
        why: Some(
            "step 1: one key counted once: the crate counts a key once toward a threshold, \
             however many codes its signature comes under, as a threshold counts the keys that \
             sign; keripy counts the signature under each code apart",
        ),
        steps: built(vec![
            signed(
                &both,
                &[(at(&keys, 0)?, 0, Some(0)), (at(&keys, 1)?, 1, Some(1))],
            )?,
            signed_twice(
                signed(&one, &[(at(&keys, 3)?, 0, Some(0))])?,
                at(&keys, 3)?,
                false,
            )?,
        ]),
    })
}

/// A committed key counts once toward the prior next threshold, however many codes its signature
/// comes under: a rotation under next threshold 2 that both committed keys sign is accepted, one
/// that one committed key signs under 2 codes waits for signatures, where keripy accepts it.
fn next_key_counted_once() -> Result<Case, Refusal> {
    let keys = keys("next-key-counted-once", 8)?;
    let committing = |first: usize| -> Result<Event, Refusal> {
        let next = vec![
            at(&keys, first + 1)?.digest()?,
            at(&keys, first + 2)?.digest()?,
        ];
        incepted(at(&keys, first)?, at(&keys, first + 1)?, |d| Draft {
            next_threshold: Some(Threshold::Count(2)),
            next_digests: next,
            ..d
        })
    };
    let (both, one) = (committing(0)?, committing(4)?);
    let by_both = {
        let listed = vec![at(&keys, 1)?.public()?, at(&keys, 2)?.public()?];
        rotated(Ilk::Rotation, &both, at(&keys, 1)?, at(&keys, 3)?, |d| {
            Draft { keys: listed, ..d }
        })?
    };
    let by_one = rotated(Ilk::Rotation, &one, at(&keys, 5)?, at(&keys, 7)?, |d| d)?;
    Ok(Case {
        name: "next-key-counted-once",
        why: Some(
            "step 3: one key counted once: the crate counts a committed key once toward the prior \
             next threshold, however many codes its signature comes under, as a threshold counts \
             the keys that sign; keripy counts the signature under each code apart, so that one \
             committed key rotates an AID whose next threshold asks for 2",
        ),
        steps: built(vec![
            signed(&both, &[(at(&keys, 0)?, 0, Some(0))])?,
            signed(
                &by_both,
                &[(at(&keys, 1)?, 0, Some(0)), (at(&keys, 2)?, 1, Some(1))],
            )?,
            signed(&one, &[(at(&keys, 4)?, 0, Some(0))])?,
            signed_twice(
                signed(&by_one, &[(at(&keys, 5)?, 0, Some(0))])?,
                at(&keys, 5)?,
                true,
            )?,
        ]),
    })
}

/// A witness counts once toward the witness threshold, however many codes its receipt comes
/// under: an inception under witness threshold 2 receipted by both its witnesses is accepted, one
/// receipted by one witness under 2 codes waits for receipts, where keripy accepts it.
fn witness_counted_once() -> Result<Case, Refusal> {
    let keys = keys("witness-counted-once", 4)?;
    let [w0, w1] = ["witness-counted-once-0", "witness-counted-once-1"].map(Witness::new);
    let listed = vec![w0.prefix()?, w1.prefix()?];
    let witnessed = |key: usize, next: usize| -> Result<Event, Refusal> {
        incepted(at(&keys, key)?, at(&keys, next)?, |d| Draft {
            witness_threshold: 2,
            witnesses: listed.clone(),
            ..d
        })
    };
    let (both, one) = (witnessed(0, 1)?, witnessed(2, 3)?);
    let indexed = w0.receipt(&one, 0)?;
    let current_only = IndexedSignature::new(&w0.prefix()?, 0, None, indexed.raw())?;
    Ok(Case {
        name: "witness-counted-once",
        why: Some(
            "step 1: one witness counted once: the crate counts a witness once toward the witness \
             threshold, however many codes its receipt comes under, as the threshold counts the \
             witnesses that receipt; keripy counts the receipt under each code apart",
        ),
        steps: built(vec![
            receipted(
                signed(&both, &[(at(&keys, 0)?, 0, Some(0))])?,
                &[(&w0, 0), (&w1, 1)],
            )?,
            signed(&one, &[(at(&keys, 2)?, 0, Some(0))])?
                .witnessed(indexed)
                .witnessed(current_only),
        ]),
    })
}

/// A seal source couple naming a rotation of the delegator that anchors no seal of the delegated
/// event changes nothing: the delegate whose couple names the approving rotation 2 and the one
/// whose couple names rotation 1 are both accepted, where keripy holds the second back until its
/// escrow pass.
fn seal_source_couple_elsewhere() -> Result<Case, Refusal> {
    let keys = keys("source-elsewhere", 4)?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        traits: vec!["EO".to_owned()],
        ..d
    })?;
    let (named, named_key) = device("source-elsewhere-named", icp.prefix())?;
    let (elsewhere, elsewhere_key) = device("source-elsewhere-other", icp.prefix())?;
    let rot1 = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| d)?;
    let rot2 = rotated(Ilk::Rotation, &rot1, at(&keys, 2)?, at(&keys, 3)?, |d| {
        Draft {
            seals: vec![seal(&named), seal(&elsewhere)],
            ..d
        }
    })?;
    Ok(Case {
        name: "seal-source-couple-elsewhere",
        why: Some(
            "step 4: seal source couple elsewhere: the crate finds the approval among its \
             delegator's accepted events whichever event a seal source couple names, as the KERI \
             specification makes the seal in the delegator's KEL the approval and a source \
             couple a reference to it; keripy drops a couple naming an event that anchors no \
             seal of the delegated event, and holds the event back until its escrow pass",
        ),
        steps: built(vec![
            signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?,
            signed(&rot1, &[(at(&keys, 1)?, 0, Some(0))])?,
            signed(&rot2, &[(at(&keys, 2)?, 0, Some(0))])?,
            signed(&named, &[(&named_key, 0, Some(0))])?.sourced(source(&rot2)),
            signed(&elsewhere, &[(&elsewhere_key, 0, Some(0))])?.sourced(source(&rot1)),
        ]),
    })
}

/// A seal source couple naming sequence number 0 changes nothing either: the delegate whose
/// couple names the approving rotation and the one whose couple names the delegator's inception
/// are both accepted, where keripy refuses the second.
fn seal_source_couple_at_zero() -> Result<Case, Refusal> {
    let keys = keys("source-at-zero", 3)?;
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        traits: vec!["EO".to_owned()],
        ..d
    })?;
    let (named, named_key) = device("source-at-zero-named", icp.prefix())?;
    let (inception, inception_key) = device("source-at-zero-inception", icp.prefix())?;
    let rot1 = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| {
        Draft {
            seals: vec![seal(&named), seal(&inception)],
            ..d
        }
    })?;
    Ok(Case {
        name: "seal-source-couple-at-zero",
        why: Some(
            "step 3: seal source couple at 0: the crate finds the approval among its delegator's \
             accepted events whichever event a seal source couple names, as the KERI \
             specification makes the seal in the delegator's KEL the approval and a source \
             couple a reference to it; keripy refuses a delegated event whose couple names \
             sequence number 0, which it takes for no delegating event",
        ),
        steps: built(vec![
            signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?,
            signed(&rot1, &[(at(&keys, 1)?, 0, Some(0))])?,
            signed(&named, &[(&named_key, 0, Some(0))])?.sourced(source(&rot1)),
            signed(&inception, &[(&inception_key, 0, Some(0))])?.sourced(source(&icp)),
        ]),
    })
}

/// A witness threshold outside its list is refused before any signature is counted: an inception
/// and a rotation setting witness threshold 2 over one witness are refused though one of their 2
/// signers signs them, and the inception and rotation setting 1 are accepted.
fn witness_threshold_first() -> Result<Case, Refusal> {
    let keys = keys("threshold-first", 10)?;
    let witness = Witness::new("threshold-first-witness");
    let listed = vec![witness.prefix()?];
    let two = |first: usize, map: fn(&Key) -> Result<Primitive, Refusal>| {
        Ok::<_, Refusal>(vec![map(at(&keys, first)?)?, map(at(&keys, first + 1)?)?])
    };
    let incepted_two = |first: usize, witness_threshold: u128| {
        Event::build(
            Ilk::Inception,
            Draft {
                key_threshold: Some(Threshold::Count(2)),
                keys: two(first, Key::public)?,
                next_threshold: Some(Threshold::Count(2)),
                next_digests: two(first + 2, Key::digest)?,
                witness_threshold,
                witnesses: listed.clone(),
                ..Draft::default()
            },
        )
    };
    let above = incepted_two(0, 2)?;
    let icp = incepted_two(4, 1)?;
    let rotation = |witness_threshold: u128| {
        Event::build(
            Ilk::Rotation,
            Draft {
                prefix: Some(icp.prefix().clone()),
                sn: 1,
                prior: Some(icp.said().clone()),
                key_threshold: Some(Threshold::Count(2)),
                keys: two(6, Key::public)?,
                next_threshold: Some(Threshold::Count(2)),
                next_digests: two(8, Key::digest)?,
                witness_threshold,
                ..Draft::default()
            },
        )
    };
    let (rotation_above, rot) = (rotation(2)?, rotation(1)?);
    let by = |event: &Event, signers: &[(&Key, u32, Option<u32>)]| {
        Ok::<_, Refusal>(signed(event, signers)?.witnessed(witness.receipt(event, 0)?))
    };
    Ok(Case {
        name: "witness-threshold-first",
        why: None,
        steps: built(vec![
            by(&above, &[(at(&keys, 0)?, 0, Some(0))])?,
            by(
                &icp,
                &[(at(&keys, 4)?, 0, Some(0)), (at(&keys, 5)?, 1, Some(1))],
            )?,
            by(&rotation_above, &[(at(&keys, 6)?, 0, Some(0))])?,
            by(
                &rot,
                &[(at(&keys, 6)?, 0, Some(0)), (at(&keys, 7)?, 1, Some(1))],
            )?,
        ]),
    })
}

/// An inception is at sequence number 0: one at 1 is refused for a new AID, and for a basic-prefix
/// AID whose key state is at 2 one at 1 and one at 5 are refused, before any position is weighed;
/// the AID's own inception and rotations are accepted.
fn inception_past_zero() -> Result<Case, Refusal> {
    let keys = keys("inception-past-zero", 4)?;
    let fresh = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft { sn: 1, ..d })?;
    let basic = at(&keys, 0)?.public()?;
    let at_sn = |sn: u128| {
        incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
            prefix: Some(basic.clone()),
            sn,
            ..d
        })
    };
    let icp = at_sn(0)?;
    let rot1 = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| d)?;
    let rot2 = rotated(Ilk::Rotation, &rot1, at(&keys, 2)?, at(&keys, 3)?, |d| d)?;
    let by_first = |event: &Event| signed(event, &[(at(&keys, 0)?, 0, Some(0))]);
    Ok(Case {
        name: "inception-past-zero",
        why: None,
        steps: built(vec![
            by_first(&fresh)?,
            by_first(&icp)?,
            signed(&rot1, &[(at(&keys, 1)?, 0, Some(0))])?,
            signed(&rot2, &[(at(&keys, 2)?, 0, Some(0))])?,
            by_first(&at_sn(1)?)?,
            by_first(&at_sn(5)?)?,
        ]),
    })
}

/// An identity whose P-256 key hands over to ML-DSA-65 keys: rotation 1 seats the first of them,
/// rotation 2 the next 2, each signing under 2 different indices, and rotation 3 a committed key
/// beside a new one, which signs into the current list alone. A rotation signed by a key it does
/// not list is refused, and one without a committed key's signature waits.
fn post_quantum() -> Result<Case, Refusal> {
    let old = Key::new("post-quantum")?;
    let keys: Vec<Key> = (0..5)
        .map(|n| Key::mldsa65(&format!("post-quantum-{n}")))
        .collect();
    let [new, thief] = ["post-quantum-new", "post-quantum-thief"].map(Key::mldsa65);
    let icp = incepted(&old, at(&keys, 0)?, |d| Draft {
        traits: vec!["EO".to_owned()],
        ..d
    })?;
    let pair = |first: &Key, second: &Key| -> Result<Vec<Primitive>, Refusal> {
        Ok(vec![first.public()?, second.public()?])
    };
    let next = vec![at(&keys, 1)?.digest()?, at(&keys, 2)?.digest()?];
    let rot1 = rotated(Ilk::Rotation, &icp, at(&keys, 0)?, at(&keys, 1)?, |d| {
        Draft {
            next_threshold: Some(Threshold::Count(2)),
            next_digests: next,
            ..d
        }
    })?;
    let crossed = pair(at(&keys, 2)?, at(&keys, 1)?)?;
    let next = vec![at(&keys, 3)?.digest()?, at(&keys, 4)?.digest()?];
    let rot2 = rotated(Ilk::Rotation, &rot1, at(&keys, 2)?, at(&keys, 3)?, |d| {
        Draft {
            key_threshold: Some(Threshold::Count(2)),
            keys: crossed,
            next_digests: next,
            ..d
        }
    })?;
    let beside = pair(&new, at(&keys, 3)?)?;
    let rot3 = rotated(Ilk::Rotation, &rot2, &new, at(&keys, 4)?, |d| Draft {
        key_threshold: Some(Threshold::Count(2)),
        keys: beside,
        ..d
    })?;
    Ok(Case {
        name: "post-quantum",
        why: None,
        steps: vec![
            Step::Built(Box::new(signed(&icp, &[(&old, 0, Some(0))])?)),
            forged(&rot1, str::to_owned, &[(&thief, 0, Some(0))])?,
            Step::Built(Box::new(signed(&rot1, &[(at(&keys, 0)?, 0, Some(0))])?)),
            Step::Built(Box::new(signed(&rot2, &[(at(&keys, 2)?, 0, Some(1))])?)),
            Step::Built(Box::new(signed(
                &rot2,
                &[(at(&keys, 2)?, 0, Some(1)), (at(&keys, 1)?, 1, Some(0))],
            )?)),
            Step::Built(Box::new(signed(&rot3, &[(&new, 0, None)])?)),
            Step::Built(Box::new(signed(
                &rot3,
                &[(&new, 0, None), (at(&keys, 3)?, 1, Some(0))],
            )?)),
        ],
    })
}

/// An identity on ML-DSA-65 keys under 2 of 3 witnesses whose AIDs are ML-DSA-65 keys: its
/// inception with one receipt waits, and with 2 is accepted. Rotation 1 cuts witness 0 and adds
/// witness 3: the cut witness's receipt alone, a couple, leaves it waiting, and the receipts of 2
/// witnesses of the list it sets beside that couple have it accepted.
fn post_quantum_witnesses() -> Result<Case, Refusal> {
    let keys: Vec<Key> = (0..3)
        .map(|n| Key::mldsa65(&format!("post-quantum-witnessed-{n}")))
        .collect();
    let witnesses: Vec<Key> = (0..4)
        .map(|n| Key::mldsa65(&format!("post-quantum-witness-{n}")))
        .collect();
    let aid = |n: usize| at(&witnesses, n)?.coded("2AAD");
    let receipt = |message: Message, n: usize, index: u32| {
        let raw = at(&witnesses, n)?.sign(message.event().text())?;
        let receipt = IndexedSignature::new(&aid(n)?, index, Some(index), &raw)?;
        Ok::<_, Refusal>(message.witnessed(receipt))
    };
    let listed = vec![aid(0)?, aid(1)?, aid(2)?];
    let icp = incepted(at(&keys, 0)?, at(&keys, 1)?, |d| Draft {
        witness_threshold: 2,
        witnesses: listed,
        traits: vec!["EO".to_owned()],
        ..d
    })?;
    let (cuts, adds) = (vec![aid(0)?], vec![aid(3)?]);
    let rot1 = rotated(Ilk::Rotation, &icp, at(&keys, 1)?, at(&keys, 2)?, |d| {
        Draft {
            witness_threshold: 2,
            cuts,
            adds,
            ..d
        }
    })?;
    let one = receipt(signed(&icp, &[(at(&keys, 0)?, 0, Some(0))])?, 0, 0)?;
    let couple = Primitive::new("1AAV", &at(&witnesses, 0)?.sign(rot1.text())?)?;
    let cut = signed(&rot1, &[(at(&keys, 1)?, 0, Some(0))])?.receipted(aid(0)?, couple);
    Ok(Case {
        name: "post-quantum-witnesses",
        why: None,
        steps: built(vec![
            one.clone(),
            receipt(one, 1, 1)?,
            cut.clone(),
            receipt(receipt(cut, 1, 0)?, 3, 2)?,
        ]),
    })
}

pub fn cases() -> Result<Vec<Case>, Refusal> {
    Ok(vec![
        identity()?,
        delegation()?,
        unsourced_delegation()?,
        listed_kinds()?,
        field_kinds()?,
        attachment_kinds()?,
        basic_prefix()?,
        non_transferable()?,
        prior_digest()?,
        witness_lists()?,
        threshold_over_keys()?,
        rotation_kind()?,
        delegated_basic_prefix()?,
        establishment_only()?,
        receipt_couple()?,
        key_counted_once()?,
        next_key_counted_once()?,
        witness_counted_once()?,
        seal_source_couple_elsewhere()?,
        seal_source_couple_at_zero()?,
        witness_threshold_first()?,
        inception_past_zero()?,
        post_quantum()?,
        post_quantum_witnesses()?,
        delegated_rotation()?,
    ])
}

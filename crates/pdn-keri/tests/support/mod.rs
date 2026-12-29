//! Keys from fixed seeds, events signed and receipted with them, and Alice's KEL built from the
//! crate's drafts. Seeds are fixed and signing is deterministic, ML-DSA's and ECDSA's too, so
//! the bytes are the same on every run.
// Each test binary uses part of this module.
#![allow(dead_code)]
// A helper of the tests fails by panicking, as a test does.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use ed25519_dalek::Signer as _;
use kerita::event::{Draft, Event, Limits};
use kerita::message::Message;
use kerita::primitive::{IndexedSignature, Primitive};
use kerita::state::KeyState;
use ml_dsa::{Keypair as _, MlDsa65, SigningKey};
use pdn_keri::draft::{self, Act, Drafted, Inception, KeyCommitment, Signer};
use pdn_keri::establishment::Establishment;
use pdn_keri::roles::{RecordKey, Recovery};
use pdn_keri::state::{IdentityState, Verdict};

pub const LIMITS: Limits = Limits {
    body: 8_192,
    list: 4_096,
    attachments: 16_384,
};

/// A key that signs an event: its public key as the event lists it, and its signature.
pub trait Signs {
    fn public(&self) -> Primitive;
    fn sign(&self, text: &[u8]) -> Vec<u8>;

    /// The digest an event commits to the key by, whatever the key's type.
    fn digest(&self) -> Primitive {
        let hash = blake3::hash(self.public().to_text().as_bytes());
        Primitive::new("E", hash.as_bytes()).unwrap()
    }

    fn commitment(&self) -> KeyCommitment {
        KeyCommitment::new(&self.public()).unwrap()
    }
}

/// An ML-DSA-65 key, as every party of a key set holds.
pub struct Key(SigningKey<MlDsa65>);

impl Key {
    pub fn new(name: &str) -> Self {
        let seed: [u8; 32] = blake3::hash(name.as_bytes()).into();
        Self(SigningKey::from_seed(&seed.into()))
    }
}

impl Signs for Key {
    fn public(&self) -> Primitive {
        Primitive::new("2AAE", &self.0.verifying_key().encode()).unwrap()
    }

    fn sign(&self, text: &[u8]) -> Vec<u8> {
        let signature = self.0.expanded_key().sign_deterministic(text, &[]).unwrap();
        signature.encode().to_vec()
    }
}

/// A P-256 key, which no key set and no record takes.
pub struct P256Key(p256::ecdsa::SigningKey);

impl P256Key {
    pub fn new(name: &str) -> Self {
        Self(p256::ecdsa::SigningKey::from_slice(blake3::hash(name.as_bytes()).as_bytes()).unwrap())
    }
}

impl P256Key {
    /// The key under `code`: `1AAJ` transferable, `1AAI` not.
    pub fn coded(&self, code: &str) -> Primitive {
        Primitive::new(code, self.0.verifying_key().to_sec1_point(true).as_bytes()).unwrap()
    }
}

impl Signs for P256Key {
    fn public(&self) -> Primitive {
        self.coded("1AAJ")
    }

    fn sign(&self, text: &[u8]) -> Vec<u8> {
        let signature: p256::ecdsa::Signature = self.0.sign(text);
        signature.to_bytes().to_vec()
    }
}

/// An Ed25519 key, which no key set takes.
pub struct EdKey(ed25519_dalek::SigningKey);

impl EdKey {
    pub fn new(name: &str) -> Self {
        Self(ed25519_dalek::SigningKey::from_bytes(
            blake3::hash(name.as_bytes()).as_bytes(),
        ))
    }
}

impl EdKey {
    /// The key under `code`: `D` transferable, `B` not.
    pub fn coded(&self, code: &str) -> Primitive {
        Primitive::new(code, self.0.verifying_key().as_bytes()).unwrap()
    }
}

impl Signs for EdKey {
    fn public(&self) -> Primitive {
        self.coded("D")
    }

    fn sign(&self, text: &[u8]) -> Vec<u8> {
        self.0.sign(text).to_bytes().to_vec()
    }
}

/// A witness, its AID its ML-DSA-65 key.
pub struct Witness(Key);

impl Witness {
    pub fn new(name: &str) -> Self {
        Self(Key::new(name))
    }

    pub fn prefix(&self) -> Primitive {
        self.coded("2AAD")
    }

    /// The witness's key under `code`: `2AAD` non-transferable, `2AAE` transferable.
    pub fn coded(&self, code: &str) -> Primitive {
        Primitive::new(code, self.0.public().raw()).unwrap()
    }

    pub fn sign(&self, event: &Event) -> Primitive {
        Primitive::new("1AAV", &self.0.sign(event.text().as_bytes())).unwrap()
    }
}

/// Key `generation` of the device or party `name`.
pub fn key(name: &str, generation: usize) -> Key {
    Key::new(&format!("{name}-{generation}"))
}

pub fn record(name: &str) -> RecordKey {
    RecordKey::new(&Key::new(&format!("{name}-record")).public()).unwrap()
}

pub fn witnesses(operator: &str) -> Vec<Witness> {
    (1..=3)
        .map(|n| Witness::new(&format!("{operator}-witness-{n}")))
        .collect()
}

pub fn prefixes(witnesses: &[Witness]) -> Vec<Primitive> {
    witnesses.iter().map(Witness::prefix).collect()
}

/// `event` signed by each key at its index among the current keys and, for a rotation, at the
/// previous next-key slot it exposes.
pub fn signed(event: &Event, signers: &[(&dyn Signs, u32, Option<u32>)]) -> Message {
    signers.iter().fold(
        Message::new(event.clone()),
        |message, (key, index, slot)| {
            let public = key.public();
            let raw = key.sign(event.text().as_bytes());
            let indexed = IndexedSignature::new(&public, *index, *slot, &raw).unwrap();
            message.signed(&public, indexed).unwrap()
        },
    )
}

/// `message` with the receipt of each witness attached in the form its list takes.
pub fn receipted(message: Message, previous: &[Primitive], by: &[&Witness]) -> Message {
    by.iter().fold(message, |message, witness| {
        let signature = witness.sign(message.event());
        draft::receipt(&message, previous, &witness.prefix(), &signature).unwrap()
    })
}

/// `event` with one field changed. A changed inception gets its SAID and its AID again.
pub fn changed(event: &Event, change: impl FnOnce(&mut Draft)) -> Event {
    let mut draft = fields(event);
    change(&mut draft);
    Event::build(event.ilk(), draft).unwrap()
}

/// The fields of `event` as a draft, an inception's AID left for the build to compute.
pub fn fields(event: &Event) -> Draft {
    Draft {
        prefix: (!event.ilk().is_inception()).then(|| event.prefix().clone()),
        sn: event.sn(),
        prior: event.prior().cloned(),
        key_threshold: event.key_threshold().cloned(),
        keys: event.keys().to_vec(),
        next_threshold: event.next_threshold().cloned(),
        next_digests: event.next_digests().to_vec(),
        witness_threshold: event.witness_threshold().unwrap_or(0),
        witnesses: event.witnesses().to_vec(),
        cuts: event.cuts().to_vec(),
        adds: event.adds().to_vec(),
        traits: event.traits().to_vec(),
        seals: event.seals().to_vec(),
        delegator: event.delegator().cloned(),
    }
}

/// A KEL as a validator holds it: its establishments, and the state they fold to.
#[derive(Clone)]
pub struct Kel {
    pub establishments: Vec<Establishment>,
    pub state: Option<IdentityState>,
}

impl Kel {
    pub fn new() -> Self {
        Self {
            establishments: Vec::new(),
            state: None,
        }
    }

    pub fn state(&self) -> &IdentityState {
        self.state.as_ref().unwrap()
    }

    /// The verdict on `establishment` under every rule, the KEL left as it is, and the state
    /// handed back beside every refusal and wait held to the one given.
    pub fn ask(&self, establishment: &Establishment) -> Result<IdentityState, Verdict> {
        IdentityState::advance(self.state.clone(), establishment).map_err(|(state, verdict)| {
            assert_eq!(state, self.state, "{verdict:?} hands back another state");
            verdict
        })
    }

    /// The verdict on `establishment` under the rules before receipts.
    pub fn ask_unreceipted(&self, establishment: &Establishment) -> Result<KeyState, Verdict> {
        IdentityState::before_receipts(self.state.as_ref(), establishment)
    }

    /// Takes `establishment` in, holding the key state the rules before receipts promise to the
    /// one every rule reaches.
    pub fn accept(&mut self, establishment: Establishment) {
        let next = self.ask(&establishment).unwrap();
        assert_eq!(
            self.ask_unreceipted(&establishment).as_ref(),
            Ok(next.key_state()),
            "the 2 questions reach different key states"
        );
        self.establishments.push(establishment);
        self.state = Some(next);
    }

    pub fn witnesses(&self) -> Vec<Primitive> {
        self.state
            .as_ref()
            .map(|s| s.key_state().witnesses().to_vec())
            .unwrap_or_default()
    }
}

/// The cast of Alice's identity: her devices' keys by generation, her paper, and 2 operators'
/// witnesses.
pub struct Alice {
    pub tellipod: Vec<Witness>,
    pub company: Vec<Witness>,
}

impl Alice {
    pub fn new() -> Self {
        Self {
            tellipod: witnesses("tellipod"),
            company: witnesses("company"),
        }
    }

    /// The inception on her phone, with a paper sheet and Tellipod's 3 witnesses.
    pub fn inception(&self) -> Drafted {
        draft::incept(&Inception {
            key: key("phone", 0).public(),
            next: key("phone", 1).commitment(),
            record_key: record("phone"),
            recovery: vec![(Recovery::Paper, key("paper", 0).commitment())],
            witnesses: prefixes(&self.tellipod),
        })
        .unwrap()
    }

    /// Her KEL after the inception: next keys phone key 1 and the paper.
    pub fn incepted(&self) -> Kel {
        let drafted = self.inception();
        let message = signed(&drafted.event, &[(&key("phone", 0), 0, None)]);
        let message = receipted(message, &[], &self.two());
        let mut kel = Kel::new();
        kel.accept(drafted.establishment(message));
        kel
    }

    /// Rotation 1, which links her laptop: next keys phone key 2, the paper and laptop key 1.
    pub fn rotation_1(kel: &Kel) -> Drafted {
        draft::rotate(
            kel.state(),
            &[signer(0, "phone", 1)],
            &[Act::Link {
                next: key("laptop", 1).commitment(),
                record_key: record("laptop"),
            }],
        )
        .unwrap()
    }

    /// Her KEL after rotation 1.
    pub fn with_laptop(&self) -> Kel {
        let mut kel = self.incepted();
        let drafted = Self::rotation_1(&kel);
        let message = signed(&drafted.event, &[(&key("phone", 1), 0, Some(0))]);
        let message = receipted(message, &kel.witnesses(), &self.two());
        kel.accept(drafted.establishment(message));
        kel
    }

    /// Rotation 2, which links her tablet, signed by the phone and the laptop: next keys phone
    /// key 3, the paper, laptop key 2 and tablet key 1.
    pub fn rotation_2(kel: &Kel) -> Drafted {
        draft::rotate(
            kel.state(),
            &[signer(0, "phone", 2), signer(2, "laptop", 1)],
            &[Act::Link {
                next: key("tablet", 1).commitment(),
                record_key: record("tablet"),
            }],
        )
        .unwrap()
    }

    /// `event`, a form of rotation 2, signed by the phone and the laptop and receipted.
    pub fn rotation_2_signed(&self, kel: &Kel, event: &Event) -> Message {
        let message = signed(
            event,
            &[
                (&key("phone", 2), 0, Some(0)),
                (&key("laptop", 1), 1, Some(2)),
            ],
        );
        receipted(message, &kel.witnesses(), &self.two())
    }

    /// Her KEL after rotation 2.
    pub fn with_tablet(&self) -> Kel {
        let mut kel = self.with_laptop();
        let drafted = Self::rotation_2(&kel);
        let message = self.rotation_2_signed(&kel, &drafted.event);
        kel.accept(drafted.establishment(message));
        kel
    }

    /// 2 of Tellipod's 3 witnesses, a majority.
    pub fn two(&self) -> Vec<&Witness> {
        self.tellipod.iter().take(2).collect()
    }
}

/// The party `name` signing at `slot` with its key `generation`, committing to the next one.
pub fn signer(slot: usize, name: &str, generation: usize) -> Signer {
    Signer {
        slot,
        key: key(name, generation).public(),
        next: Some(key(name, generation + 1).commitment()),
    }
}

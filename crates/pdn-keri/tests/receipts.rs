//! The previous witnesses' receipts, and the form a witness's receipt is attached in: Alice's
//! rotation that moves her from Tellipod's witnesses T1, T2 and T3 to her company's A1, A2 and
//! A3 (validation spec, "A rotation needs receipts from a majority of the previous witnesses";
//! rotations spec, "A witness's receipt is attached in the form its list takes").

// A helper of the tests fails by panicking, as a test does.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod support;

use kerita::message::Message;
use kerita::primitive::{IndexedSignature, Primitive};
use kerita::state::{Context, KeyState, Validator, Verdict as Kerita};
use pdn_keri::draft::{self, Act, Drafted, Refused};
use pdn_keri::state::{Verdict, fold};
use support::{Alice, Kel, Signs, Witness, key, prefixes, receipted, signed, signer};

/// The rotation after Alice's rotation 1 that removes `cuts` and adds `adds`, signed by her
/// phone and her laptop, with no receipt.
fn moving(kel: &Kel, cuts: &[Primitive], adds: &[Primitive]) -> (Drafted, Message) {
    let drafted = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &[Act::Witnesses {
            cuts: cuts.to_vec(),
            adds: adds.to_vec(),
        }],
    )
    .unwrap();
    let (phone, laptop) = (key("phone", 2), key("laptop", 1));
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let message = signed(&drafted.event, pair);
    (drafted, message)
}

struct Move {
    alice: Alice,
    kel: Kel,
    drafted: Drafted,
    bare: Message,
}

impl Move {
    fn new() -> Self {
        let alice = Alice::new();
        let kel = alice.with_laptop();
        let (drafted, bare) = moving(&kel, &prefixes(&alice.tellipod), &prefixes(&alice.company));
        Self {
            alice,
            kel,
            drafted,
            bare,
        }
    }

    fn by(&self, witnesses: &[&Witness]) -> Message {
        receipted(self.bare.clone(), &self.kel.witnesses(), witnesses)
    }

    fn ask(&self, message: Message) -> Result<u128, Verdict> {
        self.kel
            .ask(&self.drafted.establishment(message))
            .map(|state| state.key_state().sn())
    }

    /// What `kerita` alone answers, counting the receipts of the list the rotation sets.
    fn kerita(&self, message: &Message) -> Result<KeyState, Kerita> {
        let context = Context {
            accepted: self.kel.state().accepted(),
            delegator: &[],
            validator: Validator::Remote,
        };
        KeyState::accept(Some(self.kel.state().key_state()), message, context)
    }
}

const WAITS: Result<u128, Verdict> = Err(Verdict::AwaitingPreviousReceipts);

/// A rotation that replaces all 3 witnesses is accepted with 2 indexed signatures of the new
/// witnesses and the couples of 2 of the previous ones, whichever 2. Paired: with the new
/// witnesses' signatures alone, which `kerita` accepts, it waits for receipts of the previous
/// witnesses, and with one previous witness's couple too.
#[test]
fn couples_of_two_removed_witnesses_complete_the_previous_majority() {
    let m = Move::new();
    let (t, a) = (&m.alice.tellipod, &m.alice.company);
    let accepted = m.by(&[&a[0], &a[1], &t[0], &t[1]]);
    assert_eq!(accepted.witness_signatures().len(), 2);
    assert_eq!(accepted.receipts().len(), 2);
    assert_eq!(m.ask(accepted), Ok(2));
    assert_eq!(m.ask(m.by(&[&a[0], &a[1], &t[0], &t[2]])), Ok(2));

    let new_alone = m.by(&[&a[0], &a[1], &a[2]]);
    assert!(m.kerita(&new_alone).is_ok());
    assert_eq!(m.ask(new_alone), WAITS);
    assert_eq!(m.ask(m.by(&[&a[0], &a[1], &t[0]])), WAITS);
}

/// With one witness of the list the rotation sets, `kerita`'s verdict that the rotation waits
/// for receipts is passed on, whatever couples it carries.
#[test]
fn receipts_of_the_list_the_rotation_sets_come_first() {
    let m = Move::new();
    let (t, a) = (&m.alice.tellipod, &m.alice.company);
    assert_eq!(
        m.ask(m.by(&[&a[0], &t[0], &t[1]])),
        Err(Verdict::Kerita(Kerita::AwaitingReceipts))
    );
}

/// A couple counts when its signature verifies under the previous witness it names, and a
/// witness counts once. Left waiting: T2's couple signed by another key, T1's couple twice, and
/// a couple under an AID neither list holds.
#[test]
fn a_couple_counts_once_and_only_when_it_verifies() {
    let m = Move::new();
    let (t, a) = (&m.alice.tellipod, &m.alice.company);
    let with_t1 = m.by(&[&a[0], &a[1], &t[0]]);
    let event = m.bare.event();
    assert_eq!(m.ask(m.by(&[&a[0], &a[1], &t[0], &t[1]])), Ok(2));

    let forged = with_t1
        .clone()
        .receipted(t[1].prefix(), Witness::new("mallory").sign(event));
    assert_eq!(m.ask(forged), WAITS);

    let twice = with_t1.clone().receipted(t[0].prefix(), t[0].sign(event));
    assert_eq!(twice.receipts().len(), 2);
    assert_eq!(m.ask(twice), WAITS);

    let stranger = Witness::new("stranger");
    let unlisted = with_t1.receipted(stranger.prefix(), stranger.sign(event));
    assert_eq!(m.ask(unlisted), WAITS);
}

/// A rotation that replaces 1 of 3 witnesses is accepted on the indexed signatures of the 2
/// that stay, with no couple: each counts toward both lists. Paired: with the one that stays
/// and the one added it waits for receipts of the previous witnesses, and so it does with a
/// second stayer's indexed signature that another key made, which `kerita` passes over.
#[test]
fn a_witness_that_stays_counts_toward_both_lists() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let (t, a) = (&alice.tellipod, &alice.company);
    let (drafted, bare) = moving(&kel, &[t[2].prefix()], &[a[0].prefix()]);
    let receipted_by =
        |witnesses: &[&Witness]| receipted(bare.clone(), &kel.witnesses(), witnesses);
    let by = |message: Message| {
        assert_eq!(message.receipts(), []);
        kel.ask(&drafted.establishment(message))
            .map(|state| state.key_state().witnesses().to_vec())
    };
    assert_eq!(
        by(receipted_by(&[&t[0], &t[1]])),
        Ok(vec![t[0].prefix(), t[1].prefix(), a[0].prefix()])
    );
    assert_eq!(
        by(receipted_by(&[&t[0], &a[0]])),
        Err(Verdict::AwaitingPreviousReceipts)
    );

    // Attached past `draft::receipt`, which refuses a signature that does not verify.
    let raw = Witness::new("mallory").sign(bare.event());
    let forged = IndexedSignature::new(&t[1].prefix(), 1, Some(1), raw.raw()).unwrap();
    let with_forged = receipted_by(&[&t[0], &a[0]]).witnessed(forged);
    let context = Context {
        accepted: kel.state().accepted(),
        delegator: &[],
        validator: Validator::Remote,
    };
    assert!(KeyState::accept(Some(kel.state().key_state()), &with_forged, context).is_ok());
    assert_eq!(by(with_forged), Err(Verdict::AwaitingPreviousReceipts));
}

/// A fold that stops at a rotation still waiting for receipts hands back the state before it and
/// reads no further, and a fold from that state takes the rotation once its receipts are in, to
/// the state the whole KEL folds to at once.
#[test]
fn a_fold_goes_on_from_the_state_it_stopped_at() {
    let m = Move::new();
    let (t, a) = (&m.alice.tellipod, &m.alice.company);
    let waiting = m.drafted.establishment(m.by(&[&a[0], &a[1]]));
    let complete = m.drafted.establishment(m.by(&[&a[0], &a[1], &t[0], &t[1]]));
    let kel = &m.kel.establishments;

    let mut read = 0;
    let given = kel.iter().chain([&waiting, &complete]);
    let (reached, verdict) = fold(None, given.inspect(|_| read += 1)).unwrap_err();
    assert_eq!(verdict, Verdict::AwaitingPreviousReceipts);
    assert_eq!(reached, m.kel.state);
    assert_eq!(read, kel.len() + 1);

    let whole = fold(None, kel.iter().chain([&complete])).unwrap();
    assert_eq!(whole.as_ref().map(|s| s.key_state().sn()), Some(2));
    assert_eq!(fold(reached, [&complete]), Ok(whole));
}

/// A witness of the list the rotation sets gets an indexed signature at its index there, and a
/// removed witness a couple under its AID. Refused: an AID neither list holds, and a signature
/// of another key under a listed witness's AID; the message stays as it is.
#[test]
fn a_receipt_is_attached_in_the_form_its_list_takes() {
    let m = Move::new();
    let (t, a) = (&m.alice.tellipod, &m.alice.company);
    let previous = m.kel.witnesses();
    let event = m.bare.event();
    let attach = |witness: &Witness| {
        draft::receipt(&m.bare, &previous, &witness.prefix(), &witness.sign(event))
    };

    let added = attach(&a[2]).unwrap();
    assert_eq!(added.witness_signatures().len(), 1);
    assert_eq!(added.witness_signatures()[0].index(), 2);
    assert_eq!(added.receipts(), []);
    assert_eq!(attach(&a[0]).unwrap().witness_signatures()[0].index(), 0);

    let removed = attach(&t[1]).unwrap();
    assert_eq!(removed.witness_signatures(), []);
    assert_eq!(removed.receipts().len(), 1);
    assert_eq!(removed.receipts()[0].0, t[1].prefix());

    let stranger = Witness::new("stranger");
    assert!(matches!(attach(&stranger), Err(Refused::Input(_))));
    let forged = draft::receipt(&m.bare, &previous, &a[0].prefix(), &stranger.sign(event));
    assert!(matches!(forged, Err(Refused::Input(_))));
    assert_eq!(m.bare.witness_signatures(), []);
    assert_eq!(m.bare.receipts(), []);
}

/// A witness an inception lists gets an indexed signature, with no previous list to name.
#[test]
fn an_inceptions_receipt_is_an_indexed_signature() {
    let alice = Alice::new();
    let drafted = alice.inception();
    let message = signed(&drafted.event, &[(&key("phone", 0), 0, None)]);
    let t2 = &alice.tellipod[1];
    let receipted = draft::receipt(&message, &[], &t2.prefix(), &t2.sign(&drafted.event)).unwrap();
    assert_eq!(receipted.witness_signatures()[0].index(), 1);
    assert_eq!(receipted.receipts(), []);
}

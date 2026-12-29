//! Key state on the crate's own KEL: what an accepted event leaves for the layers above, and
//! events no KEL of the corpus carries.

mod support;

#[path = "support/crate_kels.rs"]
mod crate_kels;

use kerita::event::{Draft, Event, Ilk, Limits};
use kerita::message::Message;
use kerita::primitive::{IndexedSignature, Primitive, Refusal};
use kerita::state::{Context, KeyState, Slot, Validator, Verdict, fold};

const LIMITS: Limits = Limits {
    body: 16_384,
    list: 384,
    attachments: 4_096,
};

/// The identity KEL as the crate writes it, its accepted events alone: inception, rotation 1,
/// rotation 2 with both signers and rotation 3 receipted by the witnesses of the list it sets.
fn identity() -> Result<Vec<Message>, String> {
    let case = crate_kels::cases()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|c| c.name == "identity")
        .ok_or("no case identity")?;
    let messages: Vec<Message> = case
        .steps
        .into_iter()
        .filter_map(crate_kels::Step::message)
        .collect();
    let identity = messages
        .first()
        .ok_or("no inception")?
        .event()
        .prefix()
        .clone();
    let own: Vec<Message> = messages
        .into_iter()
        .filter(|m| m.event().prefix() == &identity)
        .collect();
    [0, 1, 3, 5]
        .iter()
        .map(|&n| own.get(n).cloned().ok_or_else(|| format!("no message {n}")))
        .collect()
}

fn folded(messages: &[Message]) -> Result<KeyState, Verdict> {
    fold(messages, &[]).map(|(state, _)| state)
}

/// An accepted event names each key that signed it once, with the prior next-key slot a rotation's
/// signature exposed — and the slot it exposed alone, though a relay attaches copies re-encoded to
/// claim other slots: rotation 3's laptop signature claiming the paper's slot 2 claims nothing.
#[test]
fn an_accepted_event_names_each_signing_slot_once_with_what_it_exposed() {
    let kel = identity().unwrap();
    assert_eq!(
        folded(&kel[..1]).unwrap().signers(),
        [Slot {
            index: 0,
            exposed: None
        }],
        "an inception exposes no slot"
    );
    assert_eq!(
        folded(&kel[..3]).unwrap().signers(),
        [
            Slot {
                index: 0,
                exposed: Some(1)
            },
            Slot {
                index: 1,
                exposed: Some(0)
            }
        ],
        "rotation 2: the laptop at the slot it was committed in, the phone at its own"
    );

    let rotation = kel[3].clone();
    assert_eq!(
        rotation.signatures().len(),
        2,
        "the laptop's and the phone's"
    );
    let (laptop, phone) = (&rotation.signatures()[0], &rotation.signatures()[1]);
    let key = rotation.event().keys()[0].clone();
    let claim = IndexedSignature::new(&key, 0, Some(2), laptop.raw()).unwrap();
    // The relay puts its copy first, so the genuine signature at that index comes after it.
    let relayed = rotation
        .witness_signatures()
        .iter()
        .fold(Message::new(rotation.event().clone()), |m, w| {
            m.witnessed(w.clone())
        })
        .with_signature(claim)
        .with_signature(laptop.clone())
        .with_signature(phone.clone())
        .with_signature(phone.clone());
    let mut kel = kel;
    kel[3] = relayed;
    assert_eq!(
        folded(&kel).unwrap().signers(),
        [
            Slot {
                index: 0,
                exposed: Some(0)
            },
            Slot {
                index: 1,
                exposed: Some(1)
            }
        ]
    );
}

/// `raw` with one bit changed: a signature of the same length that verifies under no key.
fn bent(raw: &[u8]) -> Vec<u8> {
    raw.iter()
        .enumerate()
        .map(|(n, byte)| if n == 5 { byte ^ 1 } else { *byte })
        .collect()
}

/// `signature` with another prior next-key slot, or other bytes.
fn again(
    event: &Event,
    signature: &IndexedSignature,
    ondex: Option<u32>,
    raw: &[u8],
) -> Result<IndexedSignature, String> {
    let index = signature.index();
    let key = usize::try_from(index)
        .ok()
        .and_then(|n| event.keys().get(n))
        .ok_or("no key at the index")?;
    IndexedSignature::new(key, index, ondex, raw).map_err(|e| e.to_string())
}

/// A signature or a receipt that does not verify, put first by a relay, hides no genuine one of
/// the same signer after it: rotation 3 is accepted. Denied: the bad signatures alone, refused,
/// and the bad receipts alone, for which it waits.
#[test]
fn a_bad_copy_put_first_hides_no_genuine_one() {
    let mut kel = identity().unwrap();
    let rotation = kel.pop().unwrap();
    let event = rotation.event();
    let state = folded(&kel).unwrap();
    let (kept, added) = (&state.witnesses()[1], &event.adds()[0]);
    let receipts = rotation.witness_signatures();
    // The witness that stays receipts by a couple, the added one by its index in the new list.
    let receipted = |m: Message, couple: &[u8], indexed: &[u8]| {
        m.receipted(kept.clone(), Primitive::new("0B", couple).unwrap())
            .witnessed(IndexedSignature::new(added, 2, Some(2), indexed).unwrap())
    };

    let bad = rotation
        .signatures()
        .iter()
        .fold(Message::new(event.clone()), |m, s| {
            m.with_signature(again(event, s, s.ondex(), &bent(s.raw())).unwrap())
        });
    let bad = receipted(bad, &bent(receipts[0].raw()), &bent(receipts[1].raw()));
    let with_receipts = |m| receipted(m, receipts[0].raw(), receipts[1].raw());
    let with_signatures = |m| {
        let genuine = rotation.signatures().iter().cloned();
        genuine.fold(m, Message::with_signature)
    };
    let ask = |message: Message| {
        let kel: Vec<Message> = kel.iter().cloned().chain([message]).collect();
        folded(&kel).map(|state| state.sn())
    };

    assert_eq!(ask(with_signatures(with_receipts(bad.clone()))), Ok(3));
    assert!(matches!(
        ask(with_receipts(bad.clone())),
        Err(Verdict::Refused(Refusal::Invalid(_)))
    ));
    assert_eq!(ask(with_signatures(bad)), Err(Verdict::AwaitingReceipts));
}

/// A signature a relay re-encodes to name no prior next-key slot, put before the genuine one,
/// hides no slot that one exposes: rotation 3 is accepted. Denied: the re-encoded ones alone,
/// which meet the rotation's threshold and not the prior next one.
#[test]
fn a_copy_that_names_no_slot_hides_no_exposed_one() {
    let mut kel = identity().unwrap();
    let rotation = kel.pop().unwrap();
    let event = rotation.event();
    let receipted = rotation
        .witness_signatures()
        .iter()
        .fold(Message::new(event.clone()), |m, w| m.witnessed(w.clone()));
    let nameless = rotation.signatures().iter().fold(receipted, |m, s| {
        m.with_signature(again(event, s, None, s.raw()).unwrap())
    });
    let genuine = rotation
        .signatures()
        .iter()
        .fold(nameless.clone(), |m, s| m.with_signature(s.clone()));

    kel.push(nameless);
    assert_eq!(folded(&kel), Err(Verdict::AwaitingSignatures));
    kel.pop();
    kel.push(genuine);
    assert_eq!(
        folded(&kel).unwrap().signers(),
        [
            Slot {
                index: 0,
                exposed: Some(0)
            },
            Slot {
                index: 1,
                exposed: Some(1)
            }
        ]
    );
}

/// A key committed in 2 prior next-key slots that signs for each counts for both, as in keripy:
/// the rotation meets next threshold 2. Denied: the same rotation signed for one of them.
#[test]
fn a_key_committed_in_two_slots_exposes_both() {
    let (icp, rotation) = crate_kels::committed_twice().unwrap();
    let one =
        Message::new(rotation.event().clone()).with_signature(rotation.signatures()[0].clone());
    assert_eq!(
        folded(&[icp.clone(), rotation]).map(|state| state.sn()),
        Ok(1)
    );
    assert_eq!(folded(&[icp, one]), Err(Verdict::AwaitingSignatures));
}

/// An interaction event of a delegated AID is accepted without its delegator's approval. Denied:
/// the AID's inception when the delegator's events approve nothing, for which it waits.
#[test]
fn a_delegated_aids_interaction_event_needs_no_approval() {
    let (approval, dip, ixn) = crate_kels::delegated_interaction().unwrap();
    let kel = [dip, ixn];
    let (state, _) = fold(&kel, &[approval]).unwrap();
    assert_eq!((state.sn(), state.ilk()), (1, Ilk::Interaction));
    assert!(matches!(
        fold(&kel, &[]),
        Err(Verdict::AwaitingDelegator { .. })
    ));
}

/// The place of an event is answered without its signatures: rotation 3, unsigned, follows
/// rotation 2. Denied: it waits before rotation 2 and before the inception, is a duplicate once
/// accepted, and is refused when its prior digest names another event.
#[test]
fn an_events_place_is_answered_without_its_signatures() {
    let kel = identity().unwrap();
    let unsigned = Message::new(kel[3].event().clone());
    let after = |count: usize| {
        let (state, accepted) = fold(&kel[..count], &[]).unwrap();
        KeyState::placed(Some(&state), &unsigned, &accepted)
    };
    assert_eq!(after(3), Ok(()));
    assert_eq!(after(2), Err(Verdict::AwaitingPrior { sn: 2 }));
    assert_eq!(after(4), Err(Verdict::Duplicate));
    assert_eq!(
        KeyState::placed(None, &unsigned, &[]),
        Err(Verdict::AwaitingPrior { sn: 0 })
    );

    let (state, accepted) = fold(&kel[..3], &[]).unwrap();
    let elsewhere = Event::build(
        Ilk::Rotation,
        Draft {
            prefix: Some(state.prefix().clone()),
            sn: 3,
            prior: Some(accepted[1].clone()),
            key_threshold: kel[3].event().key_threshold().cloned(),
            keys: kel[3].event().keys().to_vec(),
            next_threshold: kel[3].event().next_threshold().cloned(),
            next_digests: kel[3].event().next_digests().to_vec(),
            witness_threshold: 2,
            ..Draft::default()
        },
    )
    .unwrap();
    assert!(matches!(
        KeyState::placed(Some(&state), &Message::new(elsewhere), &accepted),
        Err(Verdict::Refused(Refusal::Invalid(_)))
    ));
}

/// What a remote validator asks beyond a witness is answered of the event the key state is after
/// alone: rotation 3 with its receipts passes and without them waits. Denied: rotation 2, though
/// it carries receipts of its own.
#[test]
fn only_the_latest_event_is_confirmed() {
    let kel = identity().unwrap();
    let (state, accepted) = fold(&kel[..3], &[]).unwrap();
    let unreceipted = kel[3]
        .signatures()
        .iter()
        .fold(Message::new(kel[3].event().clone()), |m, s| {
            m.with_signature(s.clone())
        });
    let context = Context {
        accepted: &accepted,
        validator: Validator::Witness,
        ..Context::default()
    };
    let next = KeyState::accept(Some(&state), &unreceipted, context).unwrap();

    assert_eq!(next.confirmed(&kel[3], &[]), Ok(()));
    assert_eq!(
        next.confirmed(&unreceipted, &[]),
        Err(Verdict::AwaitingReceipts)
    );
    assert!(matches!(
        next.confirmed(&kel[2], &[]),
        Err(Verdict::Refused(Refusal::Invalid(_)))
    ));
}

/// An event ahead of its prior waits for it, naming its sequence number, and is accepted given
/// again once the prior is: rotation 3 at key state 1 waits for 2, then follows rotation 2.
#[test]
fn an_event_ahead_of_its_prior_waits_for_it() {
    let kel = identity().unwrap();
    let (state, mut accepted) = fold(&kel[..2], &[]).unwrap();
    let given = |state: &KeyState, accepted: &[Primitive], message: &Message| {
        KeyState::accept(
            Some(state),
            message,
            Context {
                accepted,
                ..Context::default()
            },
        )
    };
    assert_eq!(
        given(&state, &accepted, &kel[3]),
        Err(Verdict::AwaitingPrior { sn: 2 })
    );
    let state = given(&state, &accepted, &kel[2]).unwrap();
    assert_eq!(state.sn(), 2);
    accepted.push(kel[2].event().said().clone());
    let state = given(&state, &accepted, &kel[3]).unwrap();
    assert_eq!(state.sn(), 3);
}

/// An event of an AID without key state that is no inception waits for the inception at sequence
/// number 0, whatever its own: rotation 1, and an interaction event at 0.
#[test]
fn an_event_before_its_inception_waits_for_it() {
    let kel = identity().unwrap();
    let icp = kel[0].event();
    let interaction = Event::build(
        Ilk::Interaction,
        Draft {
            prefix: Some(icp.prefix().clone()),
            sn: 0,
            prior: Some(icp.said().clone()),
            ..Draft::default()
        },
    )
    .unwrap();
    for message in [kel[1].clone(), Message::new(interaction)] {
        assert_eq!(
            KeyState::accept(None, &message, Context::default()),
            Err(Verdict::AwaitingPrior { sn: 0 }),
            "{} at {}",
            message.event().ilk().tag(),
            message.event().sn()
        );
    }
}

/// An event naming another AID than the key state it is given to is refused at any position: at
/// the next one, though it follows that key state's latest event and is signed by the key that
/// event committed to; at one the key state has taken; and ahead of the next one.
#[test]
fn an_event_of_another_aid_is_refused() {
    let (icp, foreign) = crate_kels::foreign_rotation().unwrap();
    let identity = identity().unwrap();
    for (kel, message, position) in [
        (std::slice::from_ref(&icp), &foreign, "the next"),
        (&identity[..3], &foreign, "a taken"),
        (std::slice::from_ref(&icp), &identity[3], "a later"),
    ] {
        let (state, accepted) = fold(kel, &[]).unwrap();
        let verdict = KeyState::accept(
            Some(&state),
            message,
            Context {
                accepted: &accepted,
                ..Context::default()
            },
        );
        assert!(
            matches!(verdict, Err(Verdict::Refused(Refusal::Invalid(_)))),
            "{position} position: {verdict:?}"
        );
    }
}

/// A receipt given as an event of a KEL is refused as invalid: the receipt is of the subset, its
/// place is not a KEL.
#[test]
fn a_receipt_given_as_an_event_is_refused() {
    let receipt = "-FAb0OKERICAACAAXrctENcf5ii15MsVCx7wxKi4muIodYJULhkOaEbvbz4cF3d4ENcf5ii15MsVCx7wxKi4muIodYJULhkOaEbvbz4cF3d4MAAA";
    let (message, _) = Message::read(receipt.as_bytes(), &LIMITS).unwrap();
    let verdict = KeyState::accept(None, &message, Context::default());
    assert!(
        matches!(verdict, Err(Verdict::Refused(Refusal::Invalid(_)))),
        "{verdict:?}"
    );
}

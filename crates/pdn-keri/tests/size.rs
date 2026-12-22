//! The size limit of a KEL with its role statements, at the limit and just past it, and the
//! measured size of a rotation (validation spec, "A KEL with its role statements stays within
//! 1,048,576 bytes"; ADR-0017 DR-13, "To verify").

// A helper of the tests fails by panicking, as a test does.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod support;

use kerita::event::Event;
use kerita::primitive::Primitive;
use pdn_keri::Rule;
use pdn_keri::draft::{self, Act, Drafted, Inception, Refused, Signer};
use pdn_keri::establishment::Establishment;
use pdn_keri::roles::Recovery;
use pdn_keri::state::Verdict;
use support::{
    Alice, EdKey, Kel, Key, Signs, Witness, changed, key, prefixes, receipted, record, signed,
    signer,
};

const LIMIT: usize = 1_048_576;
/// The paper's digest stays at slot 1 of Alice's next keys: additions follow the previous
/// order.
const PAPER: usize = 1;
/// Recovery commitments that make a rotation about 30,000 bytes, so that about 35 rotations
/// reach the limit; no rule bounds their number.
const COMMITMENTS: usize = 600;

fn size(drafted: &Drafted) -> usize {
    drafted.event.text().len() + drafted.roles.text().len()
}

fn link(name: &str) -> Act {
    Act::Link {
        next: key(name, 1).digest(),
        record_key: record(name),
    }
}

/// A digest that commits to no key anyone holds.
fn commitment(n: usize) -> Primitive {
    Primitive::new(
        "E",
        blake3::hash(format!("commitment-{n}").as_bytes()).as_bytes(),
    )
    .unwrap()
}

fn commit(range: core::ops::Range<usize>) -> Vec<Act> {
    range
        .map(|n| Act::AddRecovery {
            kind: Recovery::Service,
            next: commitment(n),
        })
        .collect()
}

/// Generation `generation` of the paper's key: an Ed25519 key for the first `short` of them,
/// whose rotations are 4 bytes shorter, and a P-256 key after.
fn paper(generation: usize, short: usize) -> Box<dyn Signs> {
    let name = format!("paper-{generation}");
    if generation < short {
        Box::new(EdKey::new(&name))
    } else {
        Box::new(Key::new(&name))
    }
}

/// Alice's KEL after her phone, alone, commits to 600 more recovery keys.
fn loaded(alice: &Alice, short: usize) -> Kel {
    let incepted = draft::incept(&Inception {
        key: key("phone", 0).public(),
        next: key("phone", 1).digest(),
        record_key: record("phone"),
        recovery: vec![(Recovery::Paper, paper(0, short).digest())],
        witnesses: prefixes(&alice.tellipod),
    })
    .unwrap();
    let phone = key("phone", 0);
    let message = signed(&incepted.event, &[(&phone, 0, None)]);
    let mut kel = Kel::new();
    kel.accept(incepted.establishment(receipted(message, &[], &alice.two())));

    let loading = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 1)],
        &commit(0..COMMITMENTS),
    )
    .unwrap();
    let phone = key("phone", 1);
    let message = signed(&loading.event, &[(&phone, 0, Some(0))]);
    kel.accept(loading.establishment(receipted(message, &kel.witnesses(), &alice.two())));
    kel
}

/// A recovery rotation signed by generation `generation` of the paper's key, committing to
/// `added` more recovery keys.
fn by_paper(kel: &Kel, generation: usize, short: usize, added: usize) -> Result<Drafted, Refused> {
    let signer = Signer {
        slot: PAPER,
        key: paper(generation, short).public(),
        next: Some(paper(generation + 1, short).digest()),
    };
    draft::rotate(
        kel.state(),
        &[signer],
        &commit(COMMITMENTS..COMMITMENTS + added),
    )
}

fn asked(
    kel: &Kel,
    drafted: &Drafted,
    event: &Event,
    signs: &dyn Signs,
    witnesses: &[&Witness],
) -> Establishment {
    let slot = u32::try_from(PAPER).unwrap();
    let alone: &[(&dyn Signs, u32, Option<u32>)] = &[(signs, 0, Some(slot))];
    let message = receipted(signed(event, alone), &kel.witnesses(), witnesses);
    drafted.establishment(message)
}

/// How many recovery rotations bring the KEL to exactly the limit, how many of them an Ed25519
/// key signs, and how many recovery keys the last one adds: the last one's additions overshoot
/// by less than one commitment's size, and each Ed25519 key takes 4 bytes back.
fn plan(alice: &Alice) -> (usize, usize, usize) {
    let kel = loaded(alice, 0);
    let left = LIMIT - kel.state().size();
    let step = size(&by_paper(&kel, 0, 0, 0).unwrap());
    let rotations = left / step;
    let short_of = left - rotations * step;
    (0..=COMMITMENTS)
        .map(|added| (added, size(&by_paper(&kel, 0, 0, added).unwrap()) - step))
        .find(|&(_, more)| more >= short_of)
        .map(|(added, more)| (rotations, (more - short_of) / 4, added))
        .unwrap()
}

/// A KEL whose events and role statements sum to exactly 1,048,576 bytes is accepted, with 2
/// receipts and with 3 alike. Refused: the next rotation, which takes the sum past the limit,
/// by the validator and by the drafting.
#[test]
fn a_kel_at_the_size_limit_is_accepted_and_the_next_rotation_refused() {
    let alice = Alice::new();
    let (rotations, short, added) = plan(&alice);
    assert!(
        short <= rotations,
        "{short} Ed25519 keys in {rotations} rotations"
    );
    let mut kel = loaded(&alice, short);
    for generation in 0..rotations - 1 {
        let drafted = by_paper(&kel, generation, short, 0).unwrap();
        let signs = paper(generation, short);
        kel.accept(asked(&kel, &drafted, &drafted.event, &*signs, &alice.two()));
    }
    let last = rotations - 1;
    let drafted = by_paper(&kel, last, short, added).unwrap();
    let signs = paper(last, short);
    let previous = kel.clone();
    kel.accept(asked(&kel, &drafted, &drafted.event, &*signs, &alice.two()));
    assert_eq!(kel.state().size(), LIMIT);

    let all: Vec<&Witness> = alice.tellipod.iter().collect();
    let with_three = asked(&previous, &drafted, &drafted.event, &*signs, &all);
    assert_eq!(with_three.message().witness_signatures().len(), 3);
    assert_eq!(previous.ask(&with_three).unwrap().size(), LIMIT);

    assert_eq!(
        by_paper(&kel, rotations, short, 0),
        Err(Refused::Rule(Rule::Size))
    );
    // The last rotation again, one position later and with nothing added to it.
    let signs = paper(rotations, short);
    let next = changed(&drafted.event, |draft| {
        draft.sn += 1;
        draft.prior = Some(kel.state().key_state().said().clone());
        draft.keys = vec![signs.public()];
        draft.next_digests[PAPER] = paper(rotations + 1, short).digest();
    });
    let past = asked(&kel, &drafted, &next, &*signs, &alice.two());
    assert_eq!(kel.ask(&past), Err(Verdict::Refused(Rule::Size)));
}

/// The size of a rotation with its role statement, as the proposal and the design state it:
/// for 2 devices and a paper, and for 32 devices, an external co-signer, a paper and the
/// recovery service.
#[test]
fn the_size_of_a_rotation_with_its_role_statement() {
    let alice = Alice::new();
    let small = alice.with_laptop();
    let pair = [signer(0, "phone", 2), signer(2, "laptop", 1)];
    let rotation = draft::rotate(small.state(), &pair, &[]).unwrap();
    assert_eq!(rotation.roles.text().len(), 168);
    assert_eq!(size(&rotation), 656);

    let many: Vec<Act> = (0..30)
        .map(|n| link(&format!("extra-{n}")))
        .chain([
            Act::SetCoSigner {
                next: key("co-signer", 0).digest(),
            },
            Act::AddRecovery {
                kind: Recovery::Service,
                next: key("service", 0).digest(),
            },
        ])
        .collect();
    let full = draft::rotate(small.state(), &pair, &many).unwrap();
    assert_eq!(full.roles.record_keys().count(), 32);
    assert_eq!(full.roles.text().len(), 60 + 32 * 52 + 3 * 4);
    assert_eq!(size(&full), 3_756);
}

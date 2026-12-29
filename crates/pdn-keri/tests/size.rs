//! What the size limit of a KEL counts, and the measured size of a rotation (validation spec, "A
//! KEL with its role statements stays within 67,108,864 bytes"). The limit itself is tested
//! beside the state that holds the sum, in `src/state.rs`.

// A helper of the tests fails by panicking, as a test does.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod support;

use pdn_keri::draft::{self, Act, Drafted};
use pdn_keri::roles::Recovery;
use support::{Alice, Signs, Witness, key, receipted, record, signed, signer};

fn size(drafted: &Drafted) -> usize {
    drafted.event.text().len() + drafted.roles.text().len()
}

fn link(name: &str) -> Act {
    Act::Link {
        next: key(name, 1).commitment(),
        record_key: record(name),
    }
}

/// The size a KEL's state holds is the sum of its events' texts and their role statements', and
/// a rotation adds the same with 2 receipts and with 3.
#[test]
fn a_kels_size_counts_events_and_statements_without_receipts() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let texts: usize = kel
        .establishments
        .iter()
        .map(|e| e.message().event().text().len() + e.roles().text().len())
        .sum();
    assert_eq!(kel.state().size(), texts);

    let rotation = Alice::rotation_2(&kel);
    let (phone, laptop) = (key("phone", 2), key("laptop", 1));
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let all: Vec<&Witness> = alice.tellipod.iter().collect();
    for witnesses in [&all[..2], &all[..]] {
        let message = receipted(signed(&rotation.event, pair), &kel.witnesses(), witnesses);
        assert_eq!(message.witness_signatures().len(), witnesses.len());
        let next = kel.ask(&rotation.establishment(message)).unwrap();
        assert_eq!(next.size(), texts + size(&rotation));
    }
}

/// The size of a rotation with its role statement: for 2 devices and a paper, and for 32
/// devices, an external co-signer, a paper and the recovery service.
#[test]
fn the_size_of_a_rotation_with_its_role_statement() {
    let alice = Alice::new();
    let small = alice.with_laptop();
    let pair = [signer(0, "phone", 2), signer(2, "laptop", 1)];
    let rotation = draft::rotate(small.state(), &pair, &[]).unwrap();
    assert_eq!(rotation.roles.text().len(), 60 + 2 * 2_612 + 4);
    assert_eq!(size(&rotation), 10_896);

    let many: Vec<Act> = (0..30)
        .map(|n| link(&format!("extra-{n}")))
        .chain([
            Act::SetCoSigner {
                next: key("co-signer", 0).commitment(),
            },
            Act::AddRecovery {
                kind: Recovery::Service,
                next: key("service", 0).commitment(),
            },
        ])
        .collect();
    let full = draft::rotate(small.state(), &pair, &many).unwrap();
    assert_eq!(full.roles.record_keys().count(), 32);
    assert_eq!(full.roles.text().len(), 64 + 32 * 2_612 + 3 * 4);
    assert_eq!(size(&full), 90_800);
}

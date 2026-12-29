//! The KELs the crate drafts for keripy to fold: Alice's identity through 2 linkings and a move
//! to another operator's witnesses, whose rotation carries 2 indexed signatures and the couples
//! of 2 removed witnesses; a recovery by paper; an identity with an external co-signer and the
//! recovery service that changes operator; and a rotation that replaces one witness.

use kerita::message::Message;
use pdn_keri::draft::{self, Act, Drafted};
use pdn_keri::roles::Recovery;

use super::support::{
    Alice, Kel, Signs, Witness, key, prefixes, receipted, record, signed, signer,
};

pub struct Case {
    pub name: &'static str,
    pub messages: Vec<Message>,
}

fn link(name: &str) -> Act {
    Act::Link {
        next: key(name, 1).commitment(),
        record_key: record(name),
    }
}

/// `drafted`, signed by the keys at the slots given and receipted by `witnesses`, accepted
/// into `kel` under every rule.
fn accept(kel: &mut Kel, drafted: &Drafted, signers: &[(&dyn Signs, u32)], witnesses: &[&Witness]) {
    let indexed: Vec<(&dyn Signs, u32, Option<u32>)> = signers
        .iter()
        .zip(0u32..)
        .map(|((key, slot), index)| (*key, index, Some(*slot)))
        .collect();
    let message = receipted(
        signed(&drafted.event, &indexed),
        &kel.witnesses(),
        witnesses,
    );
    kel.accept(drafted.establishment(message));
}

fn case(name: &'static str, kel: &Kel) -> Case {
    Case {
        name,
        messages: kel
            .establishments
            .iter()
            .map(|e| e.message().clone())
            .collect(),
    }
}

fn identity(alice: &Alice) -> Case {
    let mut kel = alice.with_tablet();
    let (t, a) = (&alice.tellipod, &alice.company);
    let moved = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 3), signer(2, "laptop", 2)],
        &[Act::Witnesses {
            cuts: prefixes(t),
            adds: prefixes(a),
        }],
    )
    .unwrap();
    accept(
        &mut kel,
        &moved,
        &[(&key("phone", 3), 0), (&key("laptop", 2), 2)],
        &[&a[0], &a[1], &t[0], &t[1]],
    );
    case("identity", &kel)
}

fn recovery(alice: &Alice) -> Case {
    let mut kel = alice.with_laptop();
    let recovered = draft::rotate(
        kel.state(),
        &[signer(1, "paper", 0)],
        &[
            Act::Revoke {
                record_key: record("phone"),
            },
            link("new-phone"),
        ],
    )
    .unwrap();
    accept(&mut kel, &recovered, &[(&key("paper", 0), 1)], &alice.two());
    case("recovery", &kel)
}

fn operator(alice: &Alice) -> Case {
    let mut kel = alice.with_laptop();
    let (t, a) = (&alice.tellipod, &alice.company);
    let enrolled = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &[
            Act::SetCoSigner {
                next: key("tellipod-co-signer", 3).commitment(),
            },
            Act::AddRecovery {
                kind: Recovery::Service,
                next: key("tellipod-service", 3).commitment(),
            },
        ],
    )
    .unwrap();
    accept(
        &mut kel,
        &enrolled,
        &[(&key("phone", 2), 0), (&key("laptop", 1), 2)],
        &alice.two(),
    );
    // The phone and the external co-signer sign the move; the co-signer's entry goes to the
    // other operator's.
    let moved = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 3), signer(3, "tellipod-co-signer", 3)],
        &[
            Act::Witnesses {
                cuts: prefixes(t),
                adds: prefixes(a),
            },
            Act::SetCoSigner {
                next: key("company-co-signer", 4).commitment(),
            },
            Act::ReplaceRecovery {
                old: key("tellipod-service", 3).digest(),
                next: key("company-service", 4).commitment(),
            },
        ],
    )
    .unwrap();
    accept(
        &mut kel,
        &moved,
        &[(&key("phone", 3), 0), (&key("tellipod-co-signer", 3), 3)],
        &[&a[0], &a[1], &a[2], &t[1], &t[2]],
    );
    case("operator", &kel)
}

fn witness_replaced(alice: &Alice) -> Case {
    let mut kel = alice.with_laptop();
    let (t, a) = (&alice.tellipod, &alice.company);
    let replaced = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &[Act::Witnesses {
            cuts: vec![t[2].prefix()],
            adds: vec![a[0].prefix()],
        }],
    )
    .unwrap();
    accept(
        &mut kel,
        &replaced,
        &[(&key("phone", 2), 0), (&key("laptop", 1), 2)],
        &[&t[0], &t[1]],
    );
    case("witness-replaced", &kel)
}

pub fn cases() -> Vec<Case> {
    let alice = Alice::new();
    vec![
        identity(&alice),
        recovery(&alice),
        operator(&alice),
        witness_replaced(&alice),
    ]
}

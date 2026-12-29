//! The events the crate drafts from acts, and what it reads of a rotation's changes (rotations
//! spec).

// A helper of the tests fails by panicking, as a test does.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod support;

use kerita::event::Seal;
use kerita::primitive::{Primitive, Refusal};
use kerita::threshold::{Threshold, Weight};
use pdn_keri::Rule;
use pdn_keri::changes::Changes;
use pdn_keri::draft::{self, Act, Drafted, Inception, KeyCommitment, Refused, Signer};
use pdn_keri::roles::{Device, Recovery, Role, RoleStatement};
use support::{
    Alice, EdKey, Kel, P256Key, Signs, Witness, changed, key, prefixes, receipted, record, signed,
    signer,
};

const HALF: (u64, u64) = (1, 2);
const ONE: (u64, u64) = (1, 1);

fn fractions(threshold: Option<&Threshold>) -> Vec<(u64, u64)> {
    match threshold {
        Some(Threshold::Weighted(clauses)) => clauses
            .as_slice()
            .iter()
            .flatten()
            .map(|w: &Weight| (w.numerator(), w.denominator()))
            .collect(),
        other => panic!("no weighted threshold: {other:?}"),
    }
}

fn link(name: &str) -> Act {
    Act::Link {
        next: key(name, 1).commitment(),
        record_key: record(name),
    }
}

fn device(kel: &Kel, name: &str) -> Device {
    Device::new(kel.state().key_state().prefix(), record(name)).unwrap()
}

/// The device `name` as the act [`link`] adds it: with the digest of its first next key.
fn linked(kel: &Kel, name: &str) -> (Device, Primitive) {
    (device(kel, name), key(name, 1).digest())
}

/// `drafted`, signed by the keys at the slots given and receipted by `witnesses`, accepted
/// into `kel`.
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

/// A drafted inception, once its device signs it, passes the rules before receipts: one
/// current key at weight 1, the trait, the device and the paper committed at 1 each. Not
/// drafted: an inception with 2 witnesses, and one with 4.
#[test]
fn a_drafted_inception_passes_the_rules_before_receipts() {
    let alice = Alice::new();
    let drafted = alice.inception();
    assert_eq!(fractions(drafted.event.key_threshold()), [ONE]);
    assert_eq!(fractions(drafted.event.next_threshold()), [ONE, ONE]);
    assert_eq!(drafted.event.traits(), ["EO"]);
    assert_eq!(drafted.event.witness_threshold(), Some(2));
    assert_eq!(drafted.event.prefix(), drafted.event.said());
    let message = signed(&drafted.event, &[(&key("phone", 0), 0, None)]);
    let state = Kel::new()
        .ask_unreceipted(&drafted.establishment(message))
        .unwrap();
    assert_eq!(state.sn(), 0);

    let under = |witnesses: Vec<Primitive>| {
        draft::incept(&Inception {
            key: key("phone", 0).public(),
            next: key("phone", 1).commitment(),
            record_key: record("phone"),
            recovery: Vec::new(),
            witnesses,
        })
    };
    let mut witnesses = prefixes(&alice.tellipod);
    witnesses.push(alice.company[0].prefix());
    assert_eq!(under(witnesses), Err(Refused::Rule(Rule::EvenWitnesses)));
    let two = under(prefixes(&alice.tellipod[..2]));
    assert_eq!(two, Err(Refused::Rule(Rule::Witnesses)));
}

/// A sole device links a second device alone: its key is the one current key at weight 1, and
/// both devices are committed at 1/2. Not drafted: the same linking signed by a key that is
/// not behind the digest it names.
#[test]
fn a_sole_device_links_a_second_device_alone() {
    let alice = Alice::new();
    let mut kel = alice.incepted();
    let drafted = Alice::rotation_1(&kel);
    assert_eq!(drafted.event.keys(), [key("phone", 1).public()]);
    assert_eq!(fractions(drafted.event.key_threshold()), [ONE]);
    assert_eq!(fractions(drafted.event.next_threshold()), [HALF, ONE, HALF]);
    accept(&mut kel, &drafted, &[(&key("phone", 1), 0)], &alice.two());
    assert_eq!(kel.state().key_state().sn(), 1);

    let wrong_key = Signer {
        slot: 0,
        key: key("laptop", 1).public(),
        next: Some(key("laptop", 2).commitment()),
    };
    assert!(matches!(
        draft::rotate(alice.incepted().state(), &[wrong_key], &[link("laptop")]),
        Err(Refused::Input(_))
    ));
}

/// A revocation that leaves one device, with no external co-signer, commits to that device at
/// weight 1, and its role statement lists that device alone.
#[test]
fn a_revocation_that_leaves_one_device_gives_it_weight_1() {
    let alice = Alice::new();
    let mut kel = alice.with_laptop();
    let drafted = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &[Act::Revoke {
            record_key: record("laptop"),
        }],
    )
    .unwrap();
    assert_eq!(fractions(drafted.event.key_threshold()), [HALF, HALF]);
    assert_eq!(fractions(drafted.event.next_threshold()), [ONE, ONE]);
    assert_eq!(
        drafted.roles.roles(),
        [
            Role::Device(record("phone")),
            Role::Recovery(Recovery::Paper)
        ]
    );
    accept(
        &mut kel,
        &drafted,
        &[(&key("phone", 2), 0), (&key("laptop", 1), 2)],
        &alice.two(),
    );
    assert_eq!(kel.state().dropped().len(), 1);
}

/// A device that does not sign keeps its commitment: the tablet's next-key digest and its
/// entry are the previous event's, and a device id stays across a rotation its device signs.
#[test]
fn a_device_that_does_not_sign_keeps_its_commitment() {
    let alice = Alice::new();
    let mut kel = alice.with_tablet();
    let before = kel.state().clone();
    let drafted = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 3), signer(2, "laptop", 2)],
        &[],
    )
    .unwrap();
    assert_eq!(
        drafted.event.next_digests()[3],
        before.key_state().next_digests()[3]
    );
    assert_eq!(drafted.roles.roles()[3], before.roles().roles()[3]);
    assert_ne!(
        drafted.event.next_digests()[0],
        before.key_state().next_digests()[0]
    );
    accept(
        &mut kel,
        &drafted,
        &[(&key("phone", 3), 0), (&key("laptop", 2), 2)],
        &alice.two(),
    );
    let aid = kel.state().key_state().prefix();
    assert_eq!(
        kel.state().roles().devices(aid).unwrap(),
        before.roles().devices(aid).unwrap()
    );
    assert_eq!(kel.state().roles().devices(aid).unwrap().len(), 3);
}

/// A recovery rotation is signed by the paper's key alone at weight 1, commits to a new paper
/// key in the place of the old, revokes the lost phone and links a new one, and is accepted.
#[test]
fn a_recovery_rotation_replaces_the_papers_key() {
    let alice = Alice::new();
    let mut kel = alice.with_laptop();
    let drafted = draft::rotate(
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
    assert_eq!(drafted.event.keys(), [key("paper", 0).public()]);
    assert_eq!(fractions(drafted.event.key_threshold()), [ONE]);
    assert_eq!(
        drafted.event.next_digests(),
        [
            key("paper", 1).digest(),
            kel.state().key_state().next_digests()[2].clone(),
            key("new-phone", 1).digest()
        ]
    );
    assert_eq!(fractions(drafted.event.next_threshold()), [ONE, HALF, HALF]);
    accept(&mut kel, &drafted, &[(&key("paper", 0), 1)], &alice.two());
    assert_eq!(kel.state().key_state().sn(), 2);
}

/// A change of operator is one rotation: all 3 witnesses, the external co-signer and the
/// recovery service's key change together, and it is accepted on a majority of each witness
/// list.
#[test]
fn a_change_of_operator_is_one_rotation() {
    let alice = Alice::new();
    let mut kel = alice.with_laptop();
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
    assert_eq!(
        fractions(enrolled.event.next_threshold()),
        [HALF, ONE, HALF, HALF, ONE]
    );
    accept(
        &mut kel,
        &enrolled,
        &[(&key("phone", 2), 0), (&key("laptop", 1), 2)],
        &alice.two(),
    );

    let (t, a) = (&alice.tellipod, &alice.company);
    let moved = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 3), signer(2, "laptop", 2)],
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
    let changes = Changes::read(kel.state(), &moved.event, &moved.roles, None).unwrap();
    assert_eq!(changes.witnesses_removed, prefixes(t));
    assert_eq!(changes.witnesses_added, prefixes(a));
    assert_eq!(
        changes.co_signer.before,
        Some(key("tellipod-co-signer", 3).digest())
    );
    assert_eq!(
        changes.co_signer.after,
        Some(key("company-co-signer", 4).digest())
    );
    assert!(!changes.co_signer.signs);
    assert_eq!(
        changes.recovery_left,
        [(Recovery::Service, key("tellipod-service", 3).digest())]
    );
    assert_eq!(
        changes.recovery_came,
        [(Recovery::Service, key("company-service", 4).digest())]
    );
    assert!(!changes.recommits_recovery());
    accept(
        &mut kel,
        &moved,
        &[(&key("phone", 3), 0), (&key("laptop", 2), 2)],
        &[&a[0], &a[1], &t[0], &t[1]],
    );
    assert_eq!(kel.witnesses(), prefixes(a));
}

/// Not drafted: a rotation whose one signer's commitment carries 1/2; one digest given to a
/// signer and to the device it links, or to the external co-signer and to the recovery service;
/// and the linking of a 33rd device, refused under the rule on 32 devices where the 32nd is
/// drafted.
#[test]
fn a_draft_the_rules_refuse_is_not_drafted() {
    let alice = Alice::new();
    let mut kel = alice.with_laptop();
    assert!(matches!(
        draft::rotate(kel.state(), &[signer(0, "phone", 2)], &[link("tablet")]),
        Err(Refused::Kerita(_))
    ));

    let pair = [signer(0, "phone", 2), signer(2, "laptop", 1)];
    let shared = key("shared", 0).commitment();
    let two_roles = [
        Act::SetCoSigner {
            next: shared.clone(),
        },
        Act::AddRecovery {
            kind: Recovery::Service,
            next: shared,
        },
    ];
    let two_devices = [Act::Link {
        next: key("phone", 3).commitment(),
        record_key: record("tablet"),
    }];
    for acts in [&two_roles[..], &two_devices[..]] {
        assert_eq!(
            draft::rotate(kel.state(), &pair, acts),
            Err(Refused::Rule(Rule::NextKeyTwice))
        );
    }

    let many: Vec<Act> = (0..30).map(|n| link(&format!("extra-{n}"))).collect();
    let full = draft::rotate(kel.state(), &pair, &many).unwrap();
    assert_eq!(full.roles.record_keys().count(), 32);
    accept(
        &mut kel,
        &full,
        &[(&key("phone", 2), 0), (&key("laptop", 1), 2)],
        &alice.two(),
    );
    assert_eq!(
        draft::rotate(
            kel.state(),
            &[signer(0, "phone", 3), signer(2, "laptop", 2)],
            &[link("one-more")]
        ),
        Err(Refused::Rule(Rule::Devices))
    );
}

/// A draft that `kerita` would refuse for its witnesses is not drafted: a change of witnesses
/// that adds the one it cuts, cuts one the previous event does not list, adds one it lists or
/// names one twice, and an inception that lists a witness twice. Drafted beside them: the change
/// that replaces 1 of 3.
#[test]
fn a_draft_kerita_would_refuse_is_not_drafted() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let (t, a) = (prefixes(&alice.tellipod), prefixes(&alice.company));
    let pair = [signer(0, "phone", 2), signer(2, "laptop", 1)];
    let moved = |cuts: &[Primitive], adds: &[Primitive]| {
        let act = Act::Witnesses {
            cuts: cuts.to_vec(),
            adds: adds.to_vec(),
        };
        draft::rotate(kel.state(), &pair, &[act])
    };
    let input = |drafted: Result<Drafted, Refused>| matches!(drafted, Err(Refused::Input(_)));
    assert!(moved(&t[2..], &a[..1]).is_ok());
    assert!(input(moved(&t[..1], &t[..1])));
    assert!(input(moved(&a[..1], &a[1..2])));
    assert!(input(moved(&[], &t[..1])));
    assert!(input(moved(&[], &[a[0].clone(), a[0].clone()])));

    let twice = draft::incept(&Inception {
        key: key("phone", 0).public(),
        next: key("phone", 1).commitment(),
        record_key: record("phone"),
        recovery: vec![(Recovery::Paper, key("paper", 0).commitment())],
        witnesses: vec![t[0].clone(), t[0].clone(), t[1].clone()],
    });
    assert!(input(twice));
}

/// An ML-DSA-65 key is committed as a next key, by the digest an event holds, and the digest
/// another device sent of it makes the same commitment. Refused, before there is an event to
/// draft: a P-256 key, an Ed25519 key and an ML-DSA-65 key under the non-transferable code; and
/// a key sent where its digest stands, an Ed25519 key too, whose text is as long as a digest's.
#[test]
fn a_next_key_is_committed_as_an_mldsa65_key_alone() {
    let laptop = key("laptop", 1);
    let own = KeyCommitment::new(&laptop.public()).unwrap();
    assert_eq!(own.digest(), &laptop.digest());
    assert_eq!(KeyCommitment::received(laptop.digest()), Ok(own));

    for other in [
        P256Key::new("laptop-1").public(),
        EdKey::new("laptop-1").public(),
        Witness::new("laptop-1").prefix(),
    ] {
        assert!(
            matches!(KeyCommitment::new(&other), Err(Refusal::Invalid(_))),
            "{}",
            other.code()
        );
    }
    for sent in [laptop.public(), EdKey::new("laptop-1").public()] {
        let code = sent.code().to_owned();
        assert!(
            matches!(KeyCommitment::received(sent), Err(Refusal::Invalid(_))),
            "{code}"
        );
    }
}

/// The changes of a rotation that links a tablet list that device as linked, with the digest of
/// its next key, and nothing else; with the witnesses replaced beside it, each witness removed
/// and added is listed too. Another key's digest in the tablet's entry shows as that digest.
#[test]
fn a_second_change_beside_the_one_named_is_read() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let linking = Alice::rotation_2(&kel);
    let changes = Changes::read(kel.state(), &linking.event, &linking.roles, None).unwrap();
    let unchanged = Changes {
        linked: vec![linked(&kel, "tablet")],
        revoked: Vec::new(),
        recommitted: Vec::new(),
        witnesses_added: Vec::new(),
        witnesses_removed: Vec::new(),
        witness_threshold: (2, 2),
        co_signer: pdn_keri::changes::CoSigner {
            before: None,
            after: None,
            signs: false,
        },
        recovery_left: Vec::new(),
        recovery_came: Vec::new(),
    };
    assert_eq!(changes, unchanged);
    assert!(changes.recommits_recovery());

    let moved = changed(&linking.event, |draft| {
        draft.next_digests[3] = key("mallory", 0).digest();
    });
    let changes = Changes::read(kel.state(), &moved, &linking.roles, None).unwrap();
    assert_eq!(
        changes.linked,
        [(device(&kel, "tablet"), key("mallory", 0).digest())]
    );

    let (t, a) = (prefixes(&alice.tellipod), prefixes(&alice.company));
    let both = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &[
            link("tablet"),
            Act::Witnesses {
                cuts: t.clone(),
                adds: a.clone(),
            },
        ],
    )
    .unwrap();
    let changes = Changes::read(kel.state(), &both.event, &both.roles, None).unwrap();
    assert_eq!(
        changes,
        Changes {
            witnesses_added: a,
            witnesses_removed: t,
            ..unchanged
        }
    );
}

/// The changes of a rotation that leaves the paper's digest out list it as left, and the
/// rotation does not commit again to every recovery key; a revoked device is listed as revoked.
#[test]
fn a_dropped_recovery_key_is_read() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let paper: Primitive = key("paper", 0).digest();
    let drafted = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &[link("watch"), Act::DropRecovery { old: paper.clone() }],
    )
    .unwrap();
    let changes = Changes::read(kel.state(), &drafted.event, &drafted.roles, None).unwrap();
    assert_eq!(changes.linked, [linked(&kel, "watch")]);
    assert_eq!(changes.recovery_left, [(Recovery::Paper, paper)]);
    assert_eq!(changes.recovery_came, []);
    assert!(!changes.recommits_recovery());

    let revoking = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &[Act::Revoke {
            record_key: record("laptop"),
        }],
    )
    .unwrap();
    let changes = Changes::read(kel.state(), &revoking.event, &revoking.roles, None).unwrap();
    assert_eq!(changes.revoked, [device(&kel, "laptop")]);
    assert!(changes.recommits_recovery());
}

/// A role statement the rotation does not anchor is not read: a rotation that links a tablet
/// and adds the recovery service's key is refused with a statement that names a device in the
/// service's place, and with its own statement the service's key reads as come.
#[test]
fn a_statement_the_rotation_does_not_anchor_is_not_read() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let service = key("mallory", 0).digest();
    let drafted = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &[
            link("tablet"),
            Act::AddRecovery {
                kind: Recovery::Service,
                next: key("mallory", 0).commitment(),
            },
        ],
    )
    .unwrap();
    let changes = Changes::read(kel.state(), &drafted.event, &drafted.roles, None).unwrap();
    assert_eq!(changes.recovery_came, [(Recovery::Service, service)]);

    let mut roles = drafted.roles.roles().to_vec();
    roles[4] = Role::Device(record("watch"));
    let shown = RoleStatement::new(roles).unwrap();
    assert!(matches!(
        Changes::read(kel.state(), &drafted.event, &shown, None),
        Err(Refusal::Invalid(_))
    ));
}

/// A rotation that does not follow the state it is read against is not read: a rival of
/// rotation 3, drafted from the state at rotation 2, is refused against the state at rotation 3
/// and reads against the state at 2 as the watch linked.
#[test]
fn a_rotation_that_does_not_follow_the_state_is_not_read() {
    let alice = Alice::new();
    let mut kel = alice.with_tablet();
    let at_2 = kel.state().clone();
    let rival = draft::rotate(
        &at_2,
        &[signer(0, "phone", 3), signer(2, "laptop", 2)],
        &[link("watch")],
    )
    .unwrap();
    let revocation = draft::rotate(
        kel.state(),
        &[signer(1, "paper", 0)],
        &[Act::Revoke {
            record_key: record("tablet"),
        }],
    )
    .unwrap();
    accept(
        &mut kel,
        &revocation,
        &[(&key("paper", 0), 1)],
        &alice.two(),
    );

    assert!(matches!(
        Changes::read(kel.state(), &rival.event, &rival.roles, None),
        Err(Refusal::Invalid(_))
    ));
    let changes = Changes::read(&at_2, &rival.event, &rival.roles, None).unwrap();
    assert_eq!(changes.linked, [linked(&kel, "watch")]);
    assert_eq!(changes.revoked, []);
}

/// A rotation that links a tablet is read by the laptop that signs it second, and by the phone
/// that asks, each giving its record key and the next key it made. Refused for the laptop,
/// although the rules accept each and without its entry each reads as the tablet linked alone:
/// mallory's digest in the laptop's entry, and the 2 devices' record keys exchanged by acts.
/// Refused too: the laptop's record key in a second entry, and in none.
#[test]
fn a_rotation_that_moves_the_readers_own_entry_is_not_read() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let honest = Alice::rotation_2(&kel);
    let read = |drafted: &Drafted, name: &str, generation: usize| {
        let (own, next) = (record(name), key(name, generation).commitment());
        let own = Some((&own, &next));
        Changes::read(kel.state(), &drafted.event, &drafted.roles, own)
    };
    let shown = |drafted: &Drafted| {
        Changes::read(kel.state(), &drafted.event, &drafted.roles, None).unwrap()
    };
    let refused = |drafted: &Drafted| {
        let read = read(drafted, "laptop", 2);
        assert!(matches!(read, Err(Refusal::Invalid(_))), "{read:?}");
    };
    assert_eq!(read(&honest, "laptop", 2), Ok(shown(&honest)));
    assert_eq!(read(&honest, "phone", 3), Ok(shown(&honest)));

    let substituted = Drafted {
        event: changed(&honest.event, |draft| {
            draft.next_digests[2] = key("mallory", 0).digest();
        }),
        roles: honest.roles.clone(),
    };
    let replace = |old: &str, new: &str| Act::ReplaceRecordKey {
        old: record(old),
        new: record(new),
    };
    let pair = [signer(0, "phone", 2), signer(2, "laptop", 1)];
    let exchanged = draft::rotate(
        kel.state(),
        &pair,
        &[
            replace("phone", "spare"),
            replace("laptop", "phone"),
            replace("spare", "laptop"),
            link("tablet"),
        ],
    )
    .unwrap();
    for moved in [&substituted, &exchanged] {
        let message = alice.rotation_2_signed(&kel, &moved.event);
        assert!(kel.ask(&moved.establishment(message)).is_ok());
        assert_eq!(shown(moved), shown(&honest));
        refused(moved);
    }

    let mut roles = honest.roles.roles().to_vec();
    roles[3] = Role::Device(record("laptop"));
    let roles = RoleStatement::new(roles).unwrap();
    let twice = Drafted {
        event: changed(&honest.event, |draft| {
            draft.seals = vec![Seal::Digest(roles.said().clone())];
        }),
        roles,
    };
    refused(&twice);
    let revoke = Act::Revoke {
        record_key: record("laptop"),
    };
    refused(&draft::rotate(kel.state(), &pair, &[revoke]).unwrap());
}

/// A rotation signed by 2 of 3 devices that holds another next-key digest for the third, under
/// the third's record key, is read as changing that device's commitment although its key did
/// not sign, though the rules refuse it; the rotation as drafted is read as changing none.
#[test]
fn a_commitment_changed_without_its_keys_signature_is_read() {
    let alice = Alice::new();
    let kel = alice.with_tablet();
    let drafted = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 3), signer(2, "laptop", 2)],
        &[],
    )
    .unwrap();
    let read = |event| {
        Changes::read(kel.state(), event, &drafted.roles, None)
            .unwrap()
            .recommitted
    };
    assert_eq!(read(&drafted.event), []);

    let moved = changed(&drafted.event, |draft| {
        draft.next_digests[3] = key("mallory", 0).digest();
    });
    assert_eq!(read(&moved), [device(&kel, "tablet")]);
}

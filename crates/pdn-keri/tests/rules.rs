//! The rules over an establishment event that read no receipt, each with the accepted case
//! beside the refused one: a form of Alice's rotation 2 with one field changed (validation
//! spec; role-statement spec, "An establishment event anchors its role statement and nothing
//! else").

// A helper of the tests fails by panicking, as a test does.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod support;

use kerita::event::{Draft, Event, Ilk, Seal};
use kerita::message::Message;
use kerita::primitive::{IndexedSignature, Primitive};
use kerita::state::{Context, KeyState, Verdict as Kerita};
use kerita::threshold::{Threshold, Weight};
use pdn_keri::Rule;
use pdn_keri::draft::{self, Act, Drafted, KeyCommitment, Signer};
use pdn_keri::establishment::Establishment;
use pdn_keri::roles::{Recovery, Role, RoleStatement};
use pdn_keri::state::{Verdict, fold};
use support::{
    Alice, EdKey, Kel, Key, P256Key, Signs, changed, fields, key, receipted, record, signed, signer,
};

const HALF: (u64, u64) = (1, 2);
const ONE: (u64, u64) = (1, 1);

fn weights(fractions: &[(u64, u64)]) -> Threshold {
    let clause = fractions
        .iter()
        .map(|&(n, d)| Weight::new(n, d).unwrap())
        .collect();
    Threshold::weighted(vec![clause]).unwrap()
}

/// The weights `roles` carry under the rule: what a draft of them commits to.
fn fitted(roles: &[Role]) -> Threshold {
    let devices = roles
        .iter()
        .filter(|r| matches!(r, Role::Device(_)))
        .count();
    let co_signers = roles.iter().filter(|r| matches!(r, Role::CoSigner)).count();
    let fractions: Vec<(u64, u64)> = roles
        .iter()
        .map(|role| match role {
            Role::Recovery(_) => ONE,
            Role::Device(_) if devices == 1 && co_signers == 0 => ONE,
            Role::Device(_) | Role::CoSigner => HALF,
        })
        .collect();
    weights(&fractions)
}

/// The act that commits a party's next key.
type Commits = fn(KeyCommitment) -> Act;

fn link_laptop(next: KeyCommitment) -> Act {
    Act::Link {
        next,
        record_key: record("laptop"),
    }
}

fn co_sign(next: KeyCommitment) -> Act {
    Act::SetCoSigner { next }
}

fn add_service(next: KeyCommitment) -> Act {
    Act::AddRecovery {
        kind: Recovery::Service,
        next,
    }
}

/// A form of rotation 2 — next keys phone key 3, the paper, laptop key 2 and tablet key 1 —
/// with `change` applied to its fields and its roles, anchoring the changed role statement,
/// signed by the phone and the laptop and receipted by 2 witnesses.
fn form(
    alice: &Alice,
    kel: &Kel,
    change: impl FnOnce(&mut Draft, &mut Vec<Role>),
) -> Establishment {
    let (event, statement) = unsigned(kel, change);
    Establishment::new(alice.rotation_2_signed(kel, &event), statement)
}

fn unsigned(kel: &Kel, change: impl FnOnce(&mut Draft, &mut Vec<Role>)) -> (Event, RoleStatement) {
    let drafted = Alice::rotation_2(kel);
    let mut roles = drafted.roles.roles().to_vec();
    let mut statement = None;
    let event = changed(&drafted.event, |draft| {
        change(draft, &mut roles);
        let anchored = RoleStatement::new(roles.clone()).unwrap();
        draft.seals = vec![Seal::Digest(anchored.said().clone())];
        statement = Some(anchored);
    });
    (event, statement.unwrap())
}

fn refused(kel: &Kel, establishment: &Establishment) -> Rule {
    match kel.ask(establishment) {
        Err(Verdict::Refused(rule)) => rule,
        other => panic!("not refused: {other:?}"),
    }
}

/// A form of the inception, signed by `signers` and receipted by 2 witnesses.
fn inception(
    alice: &Alice,
    ilk: Ilk,
    signers: &[(&dyn Signs, u32, Option<u32>)],
    change: impl FnOnce(&mut Draft),
) -> Establishment {
    let drafted = alice.inception();
    let mut draft = fields(&drafted.event);
    change(&mut draft);
    let event = Event::build(ilk, draft).unwrap();
    let message = receipted(signed(&event, signers), &[], &alice.two());
    Establishment::new(message, drafted.roles)
}

/// `kerita`, which applies none of the crate's rules, accepts `message` after `kel`.
fn kerita_accepts(kel: &Kel, message: &Message) {
    let state = kel.state();
    let context = Context {
        accepted: state.accepted(),
        ..Context::default()
    };
    assert!(KeyState::accept(Some(state.key_state()), message, context).is_ok());
}

/// Rotation 2 as drafted is accepted: the accepted side of every refusal below.
#[test]
fn rotation_2_as_drafted_is_accepted() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let next = kel.ask(&form(&alice, &kel, |_, _| {})).unwrap();
    assert_eq!(next.key_state().sn(), 2);
    assert_eq!(next.roles().roles().len(), 4);
}

/// An inception that sets `EO` once and lists one current key at weight 1 is accepted. Refused:
/// the same without the trait or with it twice, as a delegated inception, with 2 current keys,
/// and under its key as its AID.
#[test]
fn an_inception_is_establishment_only_with_one_key() {
    let alice = Alice::new();
    let phone = key("phone", 0);
    let one: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, None)];
    let kel = Kel::new();
    assert!(
        kel.ask(&inception(&alice, Ilk::Inception, one, |_| {}))
            .is_ok()
    );

    let bare = inception(&alice, Ilk::Inception, one, |d| d.traits.clear());
    assert_eq!(refused(&kel, &bare), Rule::Traits);
    let twice = inception(&alice, Ilk::Inception, one, |d| {
        d.traits.push("EO".to_owned());
    });
    assert_eq!(refused(&kel, &twice), Rule::Traits);

    let delegator = Primitive::new("E", blake3::hash(b"delegator").as_bytes()).unwrap();
    let delegated = inception(&alice, Ilk::DelegatedInception, one, |d| {
        d.delegator = Some(delegator);
    });
    assert_eq!(refused(&kel, &delegated), Rule::Delegated);

    let laptop = key("laptop", 0);
    let both: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, None), (&laptop, 1, None)];
    let two = inception(&alice, Ilk::Inception, both, |d| {
        d.keys.push(laptop.public());
        d.key_threshold = Some(weights(&[HALF, HALF]));
    });
    assert_eq!(refused(&kel, &two), Rule::InceptionKeys);

    // `kerita` takes a basic prefix under the count 1 alone, and no ML-DSA-65 key as an AID.
    let ed25519 = EdKey::new("phone-0");
    let basic = inception(&alice, Ilk::Inception, &[(&ed25519, 0, None)], |d| {
        d.prefix = Some(ed25519.public());
        d.keys = vec![ed25519.public()];
        d.key_threshold = Some(Threshold::Count(1));
    });
    assert_eq!(refused(&kel, &basic), Rule::NotSelfAddressing);
}

/// A rotation of an identity is a `rot`. Refused: the same rotation as a `drt`, which `kerita`
/// takes as a rotation of an AID nothing delegates.
#[test]
fn a_delegated_rotation_is_refused() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let (event, statement) = unsigned(&kel, |_, _| {});
    let delegated = Event::build(Ilk::DelegatedRotation, fields(&event)).unwrap();
    let establishment =
        Establishment::new(alice.rotation_2_signed(&kel, &delegated), statement.clone());
    assert_eq!(refused(&kel, &establishment), Rule::Delegated);
    let rotation = Establishment::new(alice.rotation_2_signed(&kel, &event), statement);
    assert!(kel.ask(&rotation).is_ok());
}

/// An event that anchors its role statement's digest seal alone is accepted. Refused: another
/// statement given with it, a statement of fewer entries, a second seal, no seal, and a seal of
/// another kind.
#[test]
fn an_event_anchors_its_role_statement_and_nothing_else() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let drafted = Alice::rotation_2(&kel);
    let message = alice.rotation_2_signed(&kel, &drafted.event);
    assert!(kel.ask(&drafted.establishment(message.clone())).is_ok());

    let other = Establishment::new(message, kel.state().roles().clone());
    assert_eq!(refused(&kel, &other), Rule::Statement);

    let fewer = form(&alice, &kel, |_, roles| roles.truncate(2));
    assert_eq!(refused(&kel, &fewer), Rule::Entries);

    let seal = |change: fn(&mut Vec<Seal>)| {
        let event = changed(&drafted.event, |draft| change(&mut draft.seals));
        Establishment::new(alice.rotation_2_signed(&kel, &event), drafted.roles.clone())
    };
    let second = seal(|seals| {
        let digest = Primitive::new("E", blake3::hash(b"anchored").as_bytes()).unwrap();
        seals.push(Seal::Digest(digest));
    });
    assert_eq!(refused(&kel, &second), Rule::Seal);
    assert_eq!(refused(&kel, &seal(Vec::clear)), Rule::Seal);
    let event_seal = seal(|seals| {
        let said = Primitive::new("E", blake3::hash(b"event").as_bytes()).unwrap();
        *seals = vec![Seal::Event {
            prefix: said.clone(),
            sn: 0,
            said,
        }];
    });
    assert_eq!(refused(&kel, &event_seal), Rule::Seal);
}

/// Next keys under the weights of their roles are accepted, an external co-signer at 1/2 among
/// them. Refused: the paper at 1/2, a device at 1 beside another, 2 external co-signers, and a
/// threshold given as a count, which `kerita` accepts.
#[test]
fn a_next_key_carries_the_weight_of_its_role() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let with_co_signer = form(&alice, &kel, |_, roles| roles[3] = Role::CoSigner);
    assert!(kel.ask(&with_co_signer).is_ok());

    let paper = form(&alice, &kel, |d, _| {
        d.next_threshold = Some(weights(&[HALF, HALF, HALF, HALF]));
    });
    assert_eq!(refused(&kel, &paper), Rule::Weight);

    let device = form(&alice, &kel, |d, _| {
        d.next_threshold = Some(weights(&[ONE, ONE, HALF, HALF]));
    });
    assert_eq!(refused(&kel, &device), Rule::Weight);

    let two = form(&alice, &kel, |_, roles| {
        roles[2] = Role::CoSigner;
        roles[3] = Role::CoSigner;
    });
    assert_eq!(refused(&kel, &two), Rule::CoSigners);

    let count = form(&alice, &kel, |d, _| {
        d.key_threshold = Some(Threshold::Count(2));
    });
    assert_eq!(refused(&kel, &count), Rule::Threshold);
    let next_count = form(&alice, &kel, |d, _| {
        d.next_threshold = Some(Threshold::Count(2));
    });
    assert_eq!(refused(&kel, &next_count), Rule::Threshold);
    let clauses = form(&alice, &kel, |d, _| {
        let weight = |(n, d)| Weight::new(n, d).unwrap();
        let two = vec![
            vec![weight(HALF), weight(ONE)],
            vec![weight(HALF), weight(HALF)],
        ];
        d.next_threshold = Some(Threshold::weighted(two).unwrap());
    });
    assert_eq!(refused(&kel, &clauses), Rule::Threshold);
}

/// A sole device without an external co-signer carries 1, as Alice's inception commits her
/// phone, and beside the external co-signer it carries 1/2, so that it rotates only with the
/// co-signer. Refused: the inception with the phone at 1/2, and the phone at 1 beside the
/// co-signer; not drafted: the phone dropping the co-signer alone.
#[test]
fn a_sole_device_carries_weight_1() {
    let alice = Alice::new();
    let phone = key("phone", 0);
    let one: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, None)];
    let kel = Kel::new();
    assert!(
        kel.ask(&inception(&alice, Ilk::Inception, one, |_| {}))
            .is_ok()
    );
    let half = inception(&alice, Ilk::Inception, one, |d| {
        d.next_threshold = Some(weights(&[HALF, ONE]));
    });
    assert_eq!(refused(&kel, &half), Rule::Weight);

    let mut kel = alice.incepted();
    let co_signer = key("co-signer", 0);
    let enrolled = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 1)],
        &[Act::SetCoSigner {
            next: co_signer.commitment(),
        }],
    )
    .unwrap();
    // Explicit fractions: the drafting and the validator share the rule under test.
    assert_eq!(
        enrolled.event.next_threshold(),
        Some(&weights(&[HALF, ONE, HALF]))
    );
    let phone = key("phone", 1);
    let by_phone = |event: &Event| {
        let message = signed(event, &[(&phone, 0, Some(0))]);
        receipted(message, &kel.witnesses(), &alice.two())
    };
    let heavier = changed(&enrolled.event, |d| {
        d.next_threshold = Some(weights(&[ONE, ONE, HALF]));
    });
    let heavier = Establishment::new(by_phone(&heavier), enrolled.roles.clone());
    assert_eq!(refused(&kel, &heavier), Rule::Weight);
    let message = by_phone(&enrolled.event);
    kel.accept(enrolled.establishment(message));

    assert!(matches!(
        draft::rotate(kel.state(), &[signer(0, "phone", 2)], &[Act::DropCoSigner]),
        Err(draft::Refused::Kerita(_))
    ));
    let dropped = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "co-signer", 0)],
        &[Act::DropCoSigner],
    )
    .unwrap();
    let (phone, co_signer) = (key("phone", 2), key("co-signer", 0));
    let both: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&co_signer, 1, Some(2))];
    let message = receipted(signed(&dropped.event, both), &kel.witnesses(), &alice.two());
    assert!(kel.ask(&dropped.establishment(message)).is_ok());
}

/// 2 devices that sign at their committed weights are accepted. Refused: a current key at
/// another weight than its commitment's, and a current key under no commitment beside signers
/// that meet both thresholds, which `kerita` accepts, whether that key has signed or not. A
/// committed current key that has not signed leaves the rotation waiting for signatures, though
/// the others meet both thresholds.
#[test]
fn the_current_keys_of_a_rotation_are_its_signers() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    assert!(kel.ask(&form(&alice, &kel, |_, _| {})).is_ok());

    let heavier = form(&alice, &kel, |d, _| {
        d.key_threshold = Some(weights(&[ONE, HALF]));
    });
    assert_eq!(refused(&kel, &heavier), Rule::CurrentWeight);

    let mallory = key("mallory", 0);
    let (event, statement) = unsigned(&kel, |d, _| {
        d.keys.push(mallory.public());
        d.key_threshold = Some(weights(&[HALF, HALF, HALF]));
    });
    let (phone, laptop) = (key("phone", 2), key("laptop", 1));
    let three: &[(&dyn Signs, u32, Option<u32>)] = &[
        (&phone, 0, Some(0)),
        (&laptop, 1, Some(2)),
        (&mallory, 2, None),
    ];
    let message = receipted(signed(&event, three), &kel.witnesses(), &alice.two());
    let uncommitted = Establishment::new(message, statement.clone());
    assert_eq!(refused(&kel, &uncommitted), Rule::Uncommitted);

    let unsigned_key = Establishment::new(alice.rotation_2_signed(&kel, &event), statement);
    assert_eq!(refused(&kel, &unsigned_key), Rule::Uncommitted);

    let kel = alice.with_tablet();
    let signers = [
        signer(0, "phone", 3),
        signer(2, "laptop", 2),
        signer(3, "tablet", 1),
    ];
    let drafted = draft::rotate(kel.state(), &signers, &[]).unwrap();
    let (phone, laptop) = (key("phone", 3), key("laptop", 2));
    let two: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let message = receipted(signed(&drafted.event, two), &kel.witnesses(), &alice.two());
    assert_eq!(
        kel.ask(&drafted.establishment(message)),
        Err(Verdict::Kerita(Kerita::AwaitingSignatures))
    );
}

/// A rotation that lists each of its current keys once is accepted. Refused, where `kerita`
/// accepts both and every copy has signed: the phone's key beside the laptop's and again after
/// it, and the paper's key twice.
#[test]
fn a_current_key_stands_once() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let (phone, laptop, paper) = (key("phone", 2), key("laptop", 1), key("paper", 0));
    let by_paper = draft::rotate(kel.state(), &[signer(1, "paper", 0)], &[]).unwrap();
    let ask = |drafted: &Drafted, weight, by: &[(&Key, u32)]| {
        let event = changed(&drafted.event, |d| {
            d.keys = by.iter().map(|(key, _)| key.public()).collect();
            d.key_threshold = Some(weights(&vec![weight; by.len()]));
        });
        let signers: Vec<(&dyn Signs, u32, Option<u32>)> = (0u32..)
            .zip(by)
            .map(|(index, &(key, slot))| -> (&dyn Signs, u32, Option<u32>) {
                (key, index, Some(slot))
            })
            .collect();
        let message = receipted(signed(&event, &signers), &kel.witnesses(), &alice.two());
        kerita_accepts(&kel, &message);
        kel.ask(&drafted.establishment(message)).map(|_| ())
    };
    let refused = Err(Verdict::Refused(Rule::KeyTwice));

    let by_two = Alice::rotation_2(&kel);
    assert_eq!(ask(&by_two, HALF, &[(&phone, 0), (&laptop, 2)]), Ok(()));
    let again = [(&phone, 0), (&laptop, 2), (&phone, 0)];
    assert_eq!(ask(&by_two, HALF, &again), refused);

    assert_eq!(ask(&by_paper, ONE, &[(&paper, 1)]), Ok(()));
    assert_eq!(ask(&by_paper, ONE, &[(&paper, 1), (&paper, 1)]), refused);
}

/// A signature for the recovery slot by a device's key exposes nothing: `kerita` counts the
/// laptop's signature alone, and the rotation waits for signatures (ADR-0017 DR-9).
#[test]
fn a_device_key_does_not_sign_for_the_recovery_slot() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let drafted = Alice::rotation_2(&kel);
    let (phone, laptop) = (key("phone", 2), key("laptop", 1));
    let at_paper: &[(&dyn Signs, u32, Option<u32>)] =
        &[(&phone, 0, Some(1)), (&laptop, 1, Some(2))];
    let message = receipted(
        signed(&drafted.event, at_paper),
        &kel.witnesses(),
        &alice.two(),
    );
    assert_eq!(
        kel.ask(&drafted.establishment(message)),
        Err(Verdict::Kerita(Kerita::AwaitingSignatures))
    );
}

/// A committed key whose signature exposes no digest leaves the rotation waiting for
/// signatures, under both questions, where the same signature exposing its digest is accepted:
/// the tablet's signature of rotation 3 under the current-only code, beside the phone's and the
/// laptop's, which meet the previous next threshold alone.
#[test]
fn a_signature_that_exposes_nothing_counts_as_none() {
    let alice = Alice::new();
    let kel = alice.with_tablet();
    let drafted = draft::rotate(
        kel.state(),
        &[
            signer(0, "phone", 3),
            signer(2, "laptop", 2),
            signer(3, "tablet", 1),
        ],
        &[],
    )
    .unwrap();
    let (phone, laptop, tablet) = (key("phone", 3), key("laptop", 2), key("tablet", 1));
    let by = |tablet_slot: Option<u32>| {
        let three: &[(&dyn Signs, u32, Option<u32>)] = &[
            (&phone, 0, Some(0)),
            (&laptop, 1, Some(2)),
            (&tablet, 2, tablet_slot),
        ];
        let message = receipted(
            signed(&drafted.event, three),
            &kel.witnesses(),
            &alice.two(),
        );
        drafted.establishment(message)
    };
    assert_eq!(kel.ask(&by(Some(3))).map(|s| s.key_state().sn()), Ok(3));
    let waits = Err(Verdict::Kerita(Kerita::AwaitingSignatures));
    assert_eq!(kel.ask(&by(None)).map(|_| ()), waits);
    assert_eq!(kel.ask_unreceipted(&by(None)).map(|_| ()), waits);
}

/// Rotation 2 and the inception, whose next-key digests all differ, are accepted. Refused, where
/// `kerita` accepts each: rotation 2 with the phone's new digest in the tablet's entry too, which
/// would let the phone's key sign at both and rotate alone, and with one digest as the external
/// co-signer's and the recovery service's; and the inception with the phone's digest as the
/// paper's.
#[test]
fn a_next_key_digest_stands_in_one_entry() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    assert!(kel.ask(&form(&alice, &kel, |_, _| {})).is_ok());

    let in_two_devices = form(&alice, &kel, |d, _| {
        d.next_digests[3] = d.next_digests[0].clone();
    });
    let in_two_roles = form(&alice, &kel, |d, roles| {
        for role in [Role::CoSigner, Role::Recovery(Recovery::Service)] {
            d.next_digests.push(key("shared", 0).digest());
            roles.push(role);
        }
        d.next_threshold = Some(fitted(roles));
    });
    for twice in [in_two_devices, in_two_roles] {
        kerita_accepts(&kel, twice.message());
        assert_eq!(refused(&kel, &twice), Rule::NextKeyTwice);
    }

    let phone = key("phone", 0);
    let by_phone: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, None)];
    let kel = Kel::new();
    let distinct = inception(&alice, Ilk::Inception, by_phone, |_| {});
    assert!(kel.ask(&distinct).is_ok());
    let twice = inception(&alice, Ilk::Inception, by_phone, |d| {
        d.next_digests[1] = d.next_digests[0].clone();
    });
    assert!(KeyState::accept(None, twice.message(), Context::default()).is_ok());
    assert_eq!(refused(&kel, &twice), Rule::NextKeyTwice);
}

/// The paper's digest, carried forward under recovery by paper, is accepted. Refused: the same
/// digest under the role of a device and under recovery by the service, and the tablet's digest
/// carried forward under recovery by paper, where it would weigh 1.
#[test]
fn a_carried_next_key_keeps_its_role() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    assert!(kel.ask(&form(&alice, &kel, |_, _| {})).is_ok());

    let as_device = form(&alice, &kel, |d, roles| {
        roles[1] = Role::Device(record("thief"));
        d.next_threshold = Some(fitted(roles));
    });
    assert_eq!(refused(&kel, &as_device), Rule::RoleChanged);

    let as_service = form(&alice, &kel, |_, roles| {
        roles[1] = Role::Recovery(Recovery::Service);
    });
    assert_eq!(refused(&kel, &as_service), Rule::RoleChanged);

    let kel = alice.with_tablet();
    let drafted = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 3), signer(2, "laptop", 2)],
        &[],
    )
    .unwrap();
    let mut roles = drafted.roles.roles().to_vec();
    roles[3] = Role::Recovery(Recovery::Paper);
    let statement = RoleStatement::new(roles).unwrap();
    let event = changed(&drafted.event, |d| {
        d.next_threshold = Some(weights(&[HALF, ONE, HALF, ONE]));
        d.seals = vec![Seal::Digest(statement.said().clone())];
    });
    let (phone, laptop) = (key("phone", 3), key("laptop", 2));
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let message = receipted(signed(&event, pair), &kel.witnesses(), &alice.two());
    let as_paper = Establishment::new(message, statement);
    assert_eq!(refused(&kel, &as_paper), Rule::RoleChanged);
}

/// A role statement of 32 devices is accepted. Refused: 33 devices, and one record key in 2
/// entries.
#[test]
fn a_role_statement_lists_at_most_32_devices_and_no_record_key_twice() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let devices = |more: usize| {
        form(&alice, &kel, |d, roles| {
            for n in 0..more {
                d.next_digests.push(key("extra", n).digest());
                roles.push(Role::Device(record(&format!("extra-{n}"))));
            }
            d.next_threshold = Some(fitted(roles));
        })
    };
    // Rotation 2 lists the phone, the laptop and the tablet.
    assert!(kel.ask(&devices(29)).is_ok());
    assert_eq!(refused(&kel, &devices(30)), Rule::Devices);

    let twice = form(&alice, &kel, |_, roles| {
        roles[3] = Role::Device(record("laptop"));
    });
    assert_eq!(refused(&kel, &twice), Rule::RecordKeyTwice);
}

/// A record key that a rotation dropped is refused in every later rotation, by the validator,
/// by a fold of the stored KEL and by the drafting; a device never listed is linked in its
/// place. The rotation after the next is asked too: until then the key is refused without the
/// dropped keys the state carries forward.
#[test]
fn a_dropped_record_key_is_never_listed_again() {
    let alice = Alice::new();
    let mut kel = alice.with_tablet();
    let (phone, laptop) = (key("phone", 3), key("laptop", 2));
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let revocation = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 3), signer(2, "laptop", 2)],
        &[Act::Revoke {
            record_key: record("tablet"),
        }],
    )
    .unwrap();
    let message = receipted(
        signed(&revocation.event, pair),
        &kel.witnesses(),
        &alice.two(),
    );
    kel.accept(revocation.establishment(message));
    assert_eq!(
        kel.state().dropped().iter().collect::<Vec<_>>(),
        [&record("tablet")]
    );

    let link = |name: &str| Act::Link {
        next: key(name, 1).commitment(),
        record_key: record(name),
    };
    // `drafted` with the tablet's record key in the entry its act added, signed by `pair`.
    let relabelled = |kel: &Kel, drafted: &Drafted, pair: &[(&dyn Signs, u32, Option<u32>)]| {
        let mut roles = drafted.roles.roles().to_vec();
        *roles.last_mut().unwrap() = Role::Device(record("tablet"));
        let statement = RoleStatement::new(roles).unwrap();
        let event = changed(&drafted.event, |draft| {
            draft.seals = vec![Seal::Digest(statement.said().clone())];
        });
        let message = receipted(signed(&event, pair), &kel.witnesses(), &alice.two());
        Establishment::new(message, statement)
    };

    let signers = [signer(0, "phone", 4), signer(2, "laptop", 3)];
    let watch = draft::rotate(kel.state(), &signers, &[link("watch")]).unwrap();
    assert_eq!(
        draft::rotate(kel.state(), &signers, &[link("tablet")]),
        Err(draft::Refused::Rule(Rule::RecordKeyDropped))
    );
    let (phone, laptop) = (key("phone", 4), key("laptop", 3));
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let again = relabelled(&kel, &watch, pair);
    assert_eq!(refused(&kel, &again), Rule::RecordKeyDropped);
    let stored = kel.establishments.iter().chain([&again]);
    let (reached, verdict) = fold(None, stored).unwrap_err();
    assert_eq!(verdict, Verdict::Refused(Rule::RecordKeyDropped));
    assert_eq!(reached, kel.state);
    let message = receipted(signed(&watch.event, pair), &kel.witnesses(), &alice.two());
    kel.accept(watch.establishment(message));
    assert_eq!(
        kel.state().dropped().iter().collect::<Vec<_>>(),
        [&record("tablet")]
    );

    let signers = [signer(0, "phone", 5), signer(2, "laptop", 4)];
    let lamp = draft::rotate(kel.state(), &signers, &[link("lamp")]).unwrap();
    assert_eq!(
        draft::rotate(kel.state(), &signers, &[link("tablet")]),
        Err(draft::Refused::Rule(Rule::RecordKeyDropped))
    );
    let (phone, laptop) = (key("phone", 5), key("laptop", 4));
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let again = relabelled(&kel, &lamp, pair);
    assert_eq!(refused(&kel, &again), Rule::RecordKeyDropped);
    let stored = kel.establishments.iter().chain([&again]);
    let (reached, verdict) = fold(None, stored).unwrap_err();
    assert_eq!(verdict, Verdict::Refused(Rule::RecordKeyDropped));
    assert_eq!(reached, kel.state);
    let message = receipted(signed(&lamp.event, pair), &kel.witnesses(), &alice.two());
    assert!(kel.ask(&lamp.establishment(message)).is_ok());
}

/// A rotation signed by the phone and a device, an external co-signer or the recovery service is
/// accepted when both keys are ML-DSA-65 keys. Refused, by the validator, where `kerita` accepts
/// the event, and by the drafting: the same rotation with a P-256 key of the device or of the
/// co-signer, and with an Ed25519 key of the service. Refused too: an inception by a P-256 key.
#[test]
fn every_current_key_is_an_mldsa65_key() {
    let alice = Alice::new();
    let phone = P256Key::new("phone-p256-0");
    let p256_inception = inception(&alice, Ilk::Inception, &[(&phone, 0, None)], |d| {
        d.keys = vec![phone.public()];
    });
    assert_eq!(refused(&Kel::new(), &p256_inception), Rule::KeyType);

    let mldsa = key("party", 1);
    let (p256, ed25519) = (P256Key::new("party-1"), EdKey::new("party-1"));
    let parties: [(&str, Commits, &dyn Signs); 3] = [
        ("a device", link_laptop, &p256),
        ("a co-signer", co_sign, &p256),
        ("the recovery service", add_service, &ed25519),
    ];
    for (party, act, other) in parties {
        // Rotation 1 commits the party's key at slot 2, after the phone's and the paper's, by a
        // digest the party sent: it shows no type, so the drafting takes either key's.
        let committing = |to: &dyn Signs| {
            let mut kel = alice.incepted();
            let acts = [act(KeyCommitment::received(to.digest()).unwrap())];
            let drafted = draft::rotate(kel.state(), &[signer(0, "phone", 1)], &acts).unwrap();
            let message = signed(&drafted.event, &[(&key("phone", 1), 0, Some(0))]);
            let message = receipted(message, &kel.witnesses(), &alice.two());
            kel.accept(drafted.establishment(message));
            kel
        };
        let drafted = |kel: &Kel, by: &dyn Signs| {
            let second = Signer {
                slot: 2,
                key: by.public(),
                next: Some(key("party", 2).commitment()),
            };
            draft::rotate(kel.state(), &[signer(0, "phone", 2), second], &[])
        };
        let given = |kel: &Kel, event: &Event, roles: &RoleStatement, by: &dyn Signs| {
            let phone = key("phone", 2);
            let message = signed(event, &[(&phone, 0, Some(0)), (by, 1, Some(2))]);
            let message = receipted(message, &kel.witnesses(), &alice.two());
            Establishment::new(message, roles.clone())
        };

        let kel = committing(&mldsa);
        let rotation = drafted(&kel, &mldsa).unwrap();
        let accepted = given(&kel, &rotation.event, &rotation.roles, &mldsa);
        assert!(kel.ask(&accepted).is_ok(), "{party}");

        // The same rotation, moved onto the KEL that commits the other key.
        let kel = committing(other);
        assert_eq!(
            drafted(&kel, other),
            Err(draft::Refused::Rule(Rule::KeyType)),
            "{party}"
        );
        let event = changed(&rotation.event, |draft| {
            draft.prior = Some(kel.state().key_state().said().clone());
            draft.keys[1] = other.public();
        });
        let moved = given(&kel, &event, &rotation.roles, other);
        assert_eq!(refused(&kel, &moved), Rule::KeyType, "{party}");
    }
}

/// A device that stays and does not sign keeps its next-key digest: rotation 3 is accepted when
/// the phone and the laptop sign and the tablet's digest is the previous event's, also with the
/// entries in another order, when the tablet signs and commits to a new key of its own, and when
/// it is revoked and a watch linked. Refused, where `kerita` accepts each: mallory's digest under
/// the tablet's record key, and the phone's and the laptop's digests swapped in a rotation the
/// paper signs alone.
#[test]
fn another_next_key_for_a_device_that_did_not_sign_is_refused() {
    let alice = Alice::new();
    let kel = alice.with_tablet();
    let (phone, laptop, tablet, paper) = (
        key("phone", 3),
        key("laptop", 2),
        key("tablet", 1),
        key("paper", 0),
    );
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let ask = |drafted: &Drafted,
               by: &[(&dyn Signs, u32, Option<u32>)],
               change: &dyn Fn(&mut Vec<Primitive>, &mut Vec<Role>)| {
        let mut roles = drafted.roles.roles().to_vec();
        let mut digests = drafted.event.next_digests().to_vec();
        change(&mut digests, &mut roles);
        let statement = RoleStatement::new(roles).unwrap();
        let event = changed(&drafted.event, |d| {
            d.next_digests = digests;
            d.next_threshold = Some(fitted(statement.roles()));
            d.seals = vec![Seal::Digest(statement.said().clone())];
        });
        let message = receipted(signed(&event, by), &kel.witnesses(), &alice.two());
        kerita_accepts(&kel, &message);
        kel.ask(&Establishment::new(message, statement)).map(|_| ())
    };
    let refused = Err(Verdict::Refused(Rule::Recommitted));

    let by_pair = [signer(0, "phone", 3), signer(2, "laptop", 2)];
    let drafted = draft::rotate(kel.state(), &by_pair, &[]).unwrap();
    assert_eq!(ask(&drafted, pair, &|_, _| {}), Ok(()));
    let reversed = ask(&drafted, pair, &|digests, roles| {
        digests.reverse();
        roles.reverse();
    });
    assert_eq!(reversed, Ok(()));
    let moved = ask(&drafted, pair, &|digests, _| {
        digests[3] = key("mallory", 0).digest();
    });
    assert_eq!(moved, refused);

    let signs = [signer(0, "phone", 3), signer(3, "tablet", 1)];
    let drafted = draft::rotate(kel.state(), &signs, &[]).unwrap();
    assert_ne!(
        drafted.event.next_digests()[3],
        kel.state().key_state().next_digests()[3]
    );
    let by: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&tablet, 1, Some(3))];
    assert_eq!(ask(&drafted, by, &|_, _| {}), Ok(()));

    let acts = [
        Act::Revoke {
            record_key: record("tablet"),
        },
        Act::Link {
            next: key("watch", 1).commitment(),
            record_key: record("watch"),
        },
    ];
    let drafted = draft::rotate(kel.state(), &by_pair, &acts).unwrap();
    assert_eq!(ask(&drafted, pair, &|_, _| {}), Ok(()));

    let drafted = draft::rotate(kel.state(), &[signer(1, "paper", 0)], &[]).unwrap();
    let by: &[(&dyn Signs, u32, Option<u32>)] = &[(&paper, 0, Some(1))];
    assert_eq!(ask(&drafted, by, &|_, _| {}), Ok(()));
    let swapped = ask(&drafted, by, &|digests, _| digests.swap(0, 2));
    assert_eq!(swapped, refused);
}

/// Lists of 3 and 5 witnesses under a majority are accepted by the rules before receipts.
/// Refused: a threshold of every witness, a threshold of 1, a list cut to 2, and, each of which
/// `kerita` accepts, a list of 4 under its majority, a witness under the transferable ML-DSA-65
/// code and one under a non-transferable Ed25519 or P-256 key.
#[test]
fn an_event_lists_an_odd_number_of_witnesses_under_a_majority() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let company = support::prefixes(&alice.company);
    let tellipod = support::prefixes(&alice.tellipod);
    let asked = |adds: &[Primitive], cuts: &[Primitive], threshold: u128| {
        let (event, statement) = unsigned(&kel, |d, _| {
            d.adds = adds.to_vec();
            d.cuts = cuts.to_vec();
            d.witness_threshold = threshold;
        });
        let (phone, laptop) = (key("phone", 2), key("laptop", 1));
        let pair: &[(&dyn Signs, u32, Option<u32>)] =
            &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
        kel.ask_unreceipted(&Establishment::new(signed(&event, pair), statement))
            .map(|state| state.witnesses().len())
    };
    assert_eq!(asked(&[], &[], 2), Ok(3));
    assert_eq!(asked(&company[..2], &[], 3), Ok(5));

    let refused = |rule| Err(Verdict::Refused(rule));
    assert_eq!(asked(&[], &[], 3), refused(Rule::WitnessThreshold));
    assert_eq!(asked(&[], &[], 1), refused(Rule::WitnessThreshold));
    assert_eq!(
        asked(&company[..2], &[], 4),
        refused(Rule::WitnessThreshold)
    );
    assert_eq!(asked(&[], &tellipod[2..], 2), refused(Rule::Witnesses));
    assert_eq!(asked(&company[..1], &[], 3), refused(Rule::EvenWitnesses));
    assert_eq!(asked(&company[..1], &tellipod[2..], 2), Ok(3));
    for other in [
        alice.company[0].coded("2AAE"),
        EdKey::new("company-witness-1").coded("B"),
        P256Key::new("company-witness-1").coded("1AAI"),
    ] {
        let answer = asked(core::slice::from_ref(&other), &tellipod[2..], 2);
        assert_eq!(answer, refused(Rule::WitnessKeyType), "{}", other.code());
    }
}

/// A rotation that passes every rule is answered under the rules before receipts with the
/// state it reaches, and waits for receipts under every rule. A rotation that lowers the
/// paper's weight is refused under both, whatever receipts it lacks; one the phone signed alone
/// waits for signatures under both.
#[test]
fn a_broken_rule_is_refused_before_any_wait() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let (phone, laptop) = (key("phone", 2), key("laptop", 1));
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let bare = |event: &Event, statement: RoleStatement, by: &[(&dyn Signs, u32, Option<u32>)]| {
        Establishment::new(signed(event, by), statement)
    };

    let (event, statement) = unsigned(&kel, |_, _| {});
    let passing = bare(&event, statement.clone(), pair);
    assert_eq!(kel.ask_unreceipted(&passing).unwrap().sn(), 2);
    assert_eq!(
        kel.ask(&passing),
        Err(Verdict::Kerita(Kerita::AwaitingReceipts))
    );

    let (lowered, lowered_statement) = unsigned(&kel, |d, _| {
        d.next_threshold = Some(weights(&[HALF, HALF, HALF, HALF]));
    });
    let breaking = bare(&lowered, lowered_statement, pair);
    assert_eq!(kel.ask(&breaking), Err(Verdict::Refused(Rule::Weight)));
    assert_eq!(
        kel.ask_unreceipted(&breaking).map(|_| ()),
        Err(Verdict::Refused(Rule::Weight))
    );

    let alone = bare(&event, statement, &pair[..1]);
    let waits = Verdict::Kerita(Kerita::AwaitingSignatures);
    assert_eq!(kel.ask(&alone), Err(waits.clone()));
    assert_eq!(kel.ask_unreceipted(&alone), Err(waits));
}

/// An event that breaks a rule is refused under that rule before its signatures are read: with
/// no signature at all, and with one that does not verify. Paired: the event that keeps the
/// rules, given the same way, gets `kerita`'s refusal of an unsigned event.
#[test]
fn a_broken_rule_is_refused_before_any_signature_is_read() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let (event, statement) = unsigned(&kel, |_, _| {});
    let (lowered, lowered_statement) = unsigned(&kel, |d, _| {
        d.next_threshold = Some(weights(&[HALF, HALF, HALF, HALF]));
    });
    let unread = |event: &Event| {
        let phone = key("phone", 2).public();
        let raw = key("mallory", 0).sign(event.text().as_bytes());
        let forged = IndexedSignature::new(&phone, 0, Some(0), &raw).unwrap();
        let bare = Message::new(event.clone());
        [bare.clone(), bare.with_signature(forged)]
    };
    for message in unread(&lowered) {
        let breaking = Establishment::new(message, lowered_statement.clone());
        assert_eq!(refused(&kel, &breaking), Rule::Weight);
    }
    for message in unread(&event) {
        let keeping = Establishment::new(message, statement.clone());
        assert!(matches!(
            kel.ask(&keeping),
            Err(Verdict::Kerita(Kerita::Refused(_)))
        ));
    }
}

/// An event is asked for its place before the rules, which read it against the previous event:
/// rotation 1 given again after rotation 2 is a duplicate, and a rival of it at its position
/// likely duplicitous, though the state after rotation 2 commits to none of their current keys.
/// Paired: the rival that follows rotation 2 is refused under that rule.
#[test]
fn an_event_gets_its_place_before_the_rules() {
    let alice = Alice::new();
    let kel = alice.with_tablet();
    let again = &kel.establishments[1];
    assert_eq!(kel.ask(again), Err(Verdict::Kerita(Kerita::Duplicate)));

    let rival = |sn: u128, prior: usize| {
        let event = changed(again.message().event(), |d| {
            d.sn = sn;
            d.prior = Some(kel.state().accepted()[prior].clone());
            d.keys = vec![key("mallory", 0).public()];
        });
        Establishment::new(Message::new(event), again.roles().clone())
    };
    assert!(matches!(
        kel.ask(&rival(1, 0)),
        Err(Verdict::Kerita(Kerita::LikelyDuplicitous { .. }))
    ));
    assert_eq!(refused(&kel, &rival(3, 2)), Rule::Uncommitted);
}

/// A stored KEL folds to the state it was accepted into, twice alike, whether the caller lends its
/// establishments or gives them away one by one, and that state names each accepted event by its
/// SAID; a rotation given before the one it follows gets `kerita`'s verdict that it waits for the
/// prior event.
#[test]
fn a_stored_kel_folds_to_the_state_it_was_accepted_into() {
    let alice = Alice::new();
    let kel = alice.with_tablet();
    let state = fold(None, &kel.establishments).unwrap();
    assert_eq!(state, kel.state);
    assert_eq!(fold(None, kel.establishments.iter().cloned()), Ok(state));
    let saids: Vec<_> = kel
        .establishments
        .iter()
        .map(|e| e.message().event().said().clone())
        .collect();
    assert_eq!(kel.state().accepted(), saids);
    assert_eq!(fold(None, Vec::<Establishment>::new()), Ok(None));

    let early = alice.incepted();
    assert_eq!(
        early.ask(&kel.establishments[2]),
        Err(Verdict::Kerita(Kerita::AwaitingPrior { sn: 1 }))
    );
}

/// A draft carries no signature: its event's text is what its signers sign, and a signature
/// over other bytes is not attached.
#[test]
fn a_draft_carries_no_signature() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let drafted = Alice::rotation_2(&kel);
    let phone = key("phone", 2);
    let message = signed(&drafted.event, &[(&phone, 0, Some(0))]);
    assert_eq!(message.signatures().len(), 1);
    let over_other_bytes = kerita::primitive::IndexedSignature::new(
        &phone.public(),
        0,
        Some(0),
        &phone.sign(b"another text"),
    )
    .unwrap();
    assert!(
        Message::new(drafted.event)
            .signed(&phone.public(), over_other_bytes)
            .is_err()
    );
}

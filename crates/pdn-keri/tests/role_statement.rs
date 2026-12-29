//! The role statement's form, what its reader refuses, the establishment it travels in, and the
//! device id (role-statement spec).

// A helper of the tests fails by panicking, as a test does.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod support;

use kerita::count;
use kerita::primitive::{Primitive, Refusal};
use pdn_keri::draft::{self, Act, Inception};
use pdn_keri::establishment::Establishment;
use pdn_keri::roles::{DeviceId, RecordKey, Recovery, Role, RoleStatement};
use proptest::prelude::*;
use support::{Alice, LIMITS, P256Key, Signs, key, prefixes, receipted, record, signed, signer};

const LIMIT: usize = 4_096;
/// The characters before the first entry: the count code, the domain tag and the SAID.
const FRAME: usize = 60;
/// The characters of a device's entry: its tag and an ML-DSA-65 key.
const DEVICE: usize = 4 + 2_608;
const DUMMY: &str = "############################################";

/// The roles of Alice's rotation 1: her phone, the paper and her laptop.
fn roles() -> Vec<Role> {
    vec![
        Role::Device(record("phone")),
        Role::Recovery(Recovery::Paper),
        Role::Device(record("laptop")),
    ]
}

/// `statement` with the text from `at` on replaced by `with` of the same length, and the SAID
/// computed over the result: a statement that is wrong in one place and nowhere else.
fn resealed(statement: &str, at: usize, with: &str) -> String {
    let changed = format!(
        "{}{with}{}",
        &statement[..at],
        &statement[at + with.len()..]
    );
    let dummied = format!("{}{DUMMY}{}", &changed[..16], &changed[60..]);
    let said = Primitive::new("E", blake3::hash(dummied.as_bytes()).as_bytes()).unwrap();
    format!("{}{}{}", &changed[..16], said.to_text(), &changed[60..])
}

/// The statement of 2 devices and a paper is 5,288 bytes under the generic list code, the domain
/// tag and its own SAID.
#[test]
fn a_statement_of_two_devices_and_a_paper_is_5288_bytes() {
    let statement = RoleStatement::new(roles()).unwrap();
    let text = statement.text();
    assert_eq!(text.len(), FRAME + 2 * DEVICE + 4);
    assert_eq!(text.len(), 5_288);
    assert!(text.starts_with("-JUpZpdn_role_v1E"), "{text}");
    let dummied = format!("{}{DUMMY}{}", &text[..16], &text[60..]);
    let said = Primitive::new("E", blake3::hash(dummied.as_bytes()).as_bytes()).unwrap();
    assert_eq!(statement.said(), &said);
    assert_eq!(&text[16..60], said.to_text());
    // The SAID the role-statement spec's example gives, which covers every byte: a form fixed for
    // good.
    assert_eq!(
        said.to_text(),
        "EKUqOzCUWkBbzBzcfzRqa-EwDaF27FFZBiExe6DHda4F"
    );
    let phone = record("phone");
    let laptop = record("laptop");
    assert_eq!(
        &text[FRAME..],
        format!("Xdev{}XpapXdev{}", phone.to_text(), laptop.to_text())
    );
}

/// A statement the crate wrote reads back as the same roles and writes back to the same bytes.
#[test]
fn a_written_statement_reads_back() {
    let statement = RoleStatement::new(vec![
        Role::Device(record("phone")),
        Role::CoSigner,
        Role::Recovery(Recovery::Paper),
        Role::Recovery(Recovery::Service),
    ])
    .unwrap();
    let text = format!("{}-JAA", statement.text());
    let (read, used) = RoleStatement::read(text.as_bytes(), LIMIT).unwrap();
    assert_eq!(
        used,
        statement.text().len(),
        "nothing past the group is read"
    );
    assert_eq!(read, statement);
    assert_eq!(read.roles(), statement.roles());
}

/// A statement with one character of a record key changed is refused: its SAID is no longer
/// its own.
#[test]
fn a_changed_record_key_is_refused_by_the_said() {
    let text = RoleStatement::new(roles()).unwrap().text().to_owned();
    assert!(RoleStatement::read(text.as_bytes(), LIMIT).is_ok());
    let at = text.len() - 1;
    let last = if text.ends_with('A') { "B" } else { "A" };
    let changed = format!("{}{last}", &text[..at]);
    assert!(matches!(
        RoleStatement::read(changed.as_bytes(), LIMIT),
        Err(Refusal::Invalid(_))
    ));
}

/// Each statement that is wrong in one place is refused, its SAID computed over the wrong text
/// so that the SAID check is not what refuses it.
#[test]
fn a_statement_that_is_not_canonical_is_refused() {
    let text = RoleStatement::new(roles()).unwrap().text().to_owned();
    let p256 = P256Key::new("phone-record").public();
    let p256_entry = format!("Xdev{}", p256.to_text());
    let paper = FRAME + DEVICE;
    let cases = [
        ("another domain tag", resealed(&text, 4, "Zpdn_role_v2")),
        ("a role outside the 4", resealed(&text, paper, "Xfoo")),
        (
            "a tag of another length for a role",
            resealed(&text, paper, "0Kpa"),
        ),
    ];
    for (what, statement) in cases {
        assert!(
            RoleStatement::read(statement.as_bytes(), LIMIT).is_err(),
            "{what}: {statement}"
        );
    }
    // The phone's entry with a P-256 record key, 13 quadlets where an ML-DSA-65 one takes 653.
    let shorter = format!(
        "{}{}{p256_entry}{}",
        count::write("-J", 681).unwrap(),
        &text[4..FRAME],
        &text[paper..]
    );
    let shorter = resealed(&shorter, 0, "");
    assert!(matches!(
        RoleStatement::read(shorter.as_bytes(), LIMIT),
        Err(Refusal::Invalid(_))
    ));
    assert!(RecordKey::new(&p256).is_err());
    // A key after another role's tag: the statement's last entry followed by a second key.
    let extra = format!(
        "{}{}{}",
        count::write("-J", 1_973).unwrap(),
        &text[4..],
        record("tablet").to_text()
    );
    let extra = resealed(&extra, 0, "");
    assert!(RoleStatement::read(extra.as_bytes(), LIMIT).is_err());
    // A group under another count code, and one cut short.
    assert!(RoleStatement::read(format!("-K{}", &text[2..]).as_bytes(), LIMIT).is_err());
    assert!(RoleStatement::read(&text.as_bytes()[..text.len() - 4], LIMIT).is_err());
}

/// A group larger than the caller's limit is refused as over the limit, before it is read.
#[test]
fn a_group_over_the_callers_limit_is_refused_before_it_is_read() {
    let text = RoleStatement::new(roles()).unwrap().text().to_owned();
    assert!(RoleStatement::read(text.as_bytes(), 1_321).is_ok());
    assert!(matches!(
        RoleStatement::read(text.as_bytes(), 1_320),
        Err(Refusal::OverLimit(_))
    ));
    // Only the header is given: the refusal comes from the count code alone.
    assert!(matches!(
        RoleStatement::read(&text.as_bytes()[..4], 1_320),
        Err(Refusal::OverLimit(_))
    ));
}

/// A KEL with its role statements is one stream: 2 establishments written one after the other
/// read back in order, and the bytes they take add up to the text's length.
#[test]
fn a_kel_with_its_role_statements_is_one_stream() {
    let kel = Alice::new().with_laptop();
    let text: String = kel
        .establishments
        .iter()
        .map(|e| e.to_text().unwrap())
        .collect();
    let (first, used) = Establishment::read(text.as_bytes(), &LIMITS).unwrap();
    let (second, more) = Establishment::read(&text.as_bytes()[used..], &LIMITS).unwrap();
    assert_eq!(used + more, text.len());
    assert_eq!([first, second], kel.establishments[..]);
}

/// An establishment's role statement is read under the size its event's next keys allow, not
/// under the caller's limit on a list: a rotation of 32 devices and a paper reads under a list
/// limit of 4,096 quadlets, which its statement of 20,911 passes. Refused before it is read: an
/// inception's message followed by a statement of 3 devices, past the 1,320 quadlets its 2 next
/// keys allow.
#[test]
fn a_statement_is_read_under_the_limit_its_event_sets() {
    let alice = Alice::new();
    let kel = alice.with_laptop();
    let links: Vec<Act> = (0..30)
        .map(|n| Act::Link {
            next: key(&format!("extra-{n}"), 1).commitment(),
            record_key: record(&format!("extra-{n}")),
        })
        .collect();
    let full = draft::rotate(
        kel.state(),
        &[signer(0, "phone", 2), signer(2, "laptop", 1)],
        &links,
    )
    .unwrap();
    // Past 4,095 quadlets the group stands under the big count code, 8 characters.
    assert_eq!(full.roles.text().len(), 8 + 20_911 * 4);
    let (phone, laptop) = (key("phone", 2), key("laptop", 1));
    let pair: &[(&dyn Signs, u32, Option<u32>)] = &[(&phone, 0, Some(0)), (&laptop, 1, Some(2))];
    let message = receipted(signed(&full.event, pair), &kel.witnesses(), &alice.two());
    let establishment = full.establishment(message);
    let text = establishment.to_text().unwrap();
    assert_eq!(LIMITS.list, 4_096);
    let (read, used) = Establishment::read(text.as_bytes(), &LIMITS).unwrap();
    assert_eq!((read, used), (establishment, text.len()));

    let inception = kel.establishments[0].message().to_text().unwrap();
    let three = ["phone", "laptop", "tablet"].map(|name| Role::Device(record(name)));
    let statement = RoleStatement::new(three.to_vec()).unwrap();
    let text = format!("{inception}{}", statement.text());
    assert!(matches!(
        Establishment::read(text.as_bytes(), &LIMITS),
        Err(Refusal::OverLimit(_))
    ));
}

/// An inception of one device without a recovery key is read, its statement exactly as large as
/// its one next key allows: only a statement of devices alone reaches that size. Refused: the
/// same inception followed by a statement with the smallest entry more, a paper's.
#[test]
fn a_statement_of_the_largest_size_its_event_allows_is_read() {
    let alice = Alice::new();
    let drafted = draft::incept(&Inception {
        key: key("phone", 0).public(),
        next: key("phone", 1).commitment(),
        record_key: record("phone"),
        recovery: vec![],
        witnesses: prefixes(&alice.tellipod),
    })
    .unwrap();
    assert_eq!(drafted.roles.text().len(), FRAME + DEVICE);
    let message = signed(&drafted.event, &[(&key("phone", 0), 0, None)]);
    let establishment = drafted.establishment(receipted(message, &[], &alice.two()));
    let text = establishment.to_text().unwrap();
    assert_eq!(
        Establishment::read(text.as_bytes(), &LIMITS),
        Ok((establishment.clone(), text.len()))
    );

    let larger = RoleStatement::new(vec![
        Role::Device(record("phone")),
        Role::Recovery(Recovery::Paper),
    ])
    .unwrap();
    assert_eq!(larger.text().len(), FRAME + DEVICE + 4);
    let inception = establishment.message().to_text().unwrap();
    let text = format!("{inception}{}", larger.text());
    assert!(matches!(
        Establishment::read(text.as_bytes(), &LIMITS),
        Err(Refusal::OverLimit(_))
    ));
}

/// One record key in 2 identities gives 2 device ids, and the same inputs the same id: the
/// values the role-statement spec's example gives.
#[test]
fn one_record_key_in_two_identities_gives_two_device_ids() {
    let alice = Primitive::read("EHuuIxS7ZG31H211XyHDJREVpMGFDNvEtV_p8TFAoQyp").unwrap();
    let mallory = Primitive::new("E", blake3::hash(b"mallory").as_bytes()).unwrap();
    assert_eq!(
        mallory.to_text(),
        "ELC0iFt9x953Wt9qSWmn_YnHPvVJtq7LV7olAjtIqm9e"
    );
    let key = record("phone");
    let text = key.to_text();
    assert!(text.starts_with("2AAEAJecZjGqO8qS") && text.ends_with("CkMxSPBGOU"));
    let id = DeviceId::new(&alice, &key).unwrap();
    assert_eq!(id.to_text(), "EB2LnmjbZIWuBaao8_6DTjw6mQJLwQOhxgaLlImUMsS-");
    assert_eq!(id, DeviceId::new(&alice, &key).unwrap());
    assert_eq!(
        DeviceId::new(&mallory, &key).unwrap().to_text(),
        "EIOd1qjk_pTuzpbroe9tb_Gw6TQ6DdNUOrNzbTlDNgbv"
    );
    assert_ne!(id, DeviceId::new(&alice, &record("laptop")).unwrap());
}

proptest! {
    /// Arbitrary bytes are read as a statement that writes back to the bytes it took, or
    /// refused; nothing past the caller's limit is read.
    #[test]
    fn arbitrary_bytes_are_read_or_refused(bytes in proptest::collection::vec(any::<u8>(), 0..400)) {
        if let Ok((statement, used)) = RoleStatement::read(&bytes, LIMIT) {
            prop_assert_eq!(statement.text().as_bytes(), &bytes[..used]);
        }
    }

    /// A written statement with one character changed is read as itself or refused, and with a
    /// limit below its size it is refused as over the limit.
    #[test]
    fn a_statement_with_one_character_changed_is_read_or_refused(
        devices in 0usize..6,
        at in 0usize..16_384,
        with in proptest::char::range('-', 'z'),
    ) {
        let roles: Vec<Role> = (0..devices)
            .map(|n| Role::Device(record(&format!("device-{n}"))))
            .chain([Role::Recovery(Recovery::Paper)])
            .collect();
        let text = RoleStatement::new(roles).unwrap().text().to_owned();
        let at = at % text.len();
        let mut changed = text.clone().into_bytes();
        changed[at] = u8::try_from(with).unwrap();
        if let Ok((statement, used)) = RoleStatement::read(&changed, LIMIT) {
            prop_assert_eq!(statement.text().as_bytes(), &changed[..used]);
        }
        let quadlets = text.len() / 4 - 1;
        prop_assert!(matches!(
            RoleStatement::read(text.as_bytes(), quadlets - 1),
            Err(Refusal::OverLimit(_))
        ));
    }
}

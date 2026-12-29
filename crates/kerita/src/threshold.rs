//! A signing threshold: a count of keys, or clauses of fractional weights, every clause met.
//! Spec: `kerita/key-state`, "Thresholds are numeric or weighted".

use alloc::borrow::ToOwned;
use alloc::vec::Vec;
use core::fmt;
use core::num::{IntErrorKind, ParseIntError};

use crate::primitive::{Primitive, Refusal};
use kerita_cesr::{bext, number};

/// A key's weight: a reduced fraction from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Weight {
    numerator: u64,
    denominator: u64,
}

impl Weight {
    /// The weight `numerator/denominator`, reduced; one past 1 is malformed.
    pub fn new(numerator: u64, denominator: u64) -> Result<Self, Refusal> {
        if denominator == 0 || numerator > denominator {
            return Err(Refusal::Malformed(alloc::format!(
                "weight {numerator}/{denominator}"
            )));
        }
        let divisor = gcd(numerator, denominator);
        Ok(Self {
            numerator: numerator / divisor,
            denominator: denominator / divisor,
        })
    }

    fn parse(text: &str) -> Result<Self, Refusal> {
        let part = |digits: &str| {
            digits.parse().map_err(|e: ParseIntError| match e.kind() {
                IntErrorKind::PosOverflow => imprecise(),
                _ => Refusal::Malformed(alloc::format!("weight {text:?}")),
            })
        };
        match text.split_once('/') {
            Some((numerator, denominator)) => Self::new(part(numerator)?, part(denominator)?),
            None => Self::new(part(text)?, 1),
        }
    }

    pub fn numerator(self) -> u64 {
        self.numerator
    }

    pub fn denominator(self) -> u64 {
        self.denominator
    }
}

impl fmt::Display for Weight {
    /// As keripy writes a weight: `1/2`, or `1` and `0` whole.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.numerator == 0 || self.numerator == self.denominator {
            write!(f, "{}", self.numerator / self.denominator.max(1))
        } else {
            write!(f, "{}/{}", self.numerator, self.denominator)
        }
    }
}

/// A signing threshold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Threshold {
    /// At least this many keys; 0 is met by no signature, as keripy's.
    Count(u128),
    /// Clauses over consecutive keys, each met when the weights of its signing keys reach 1.
    Weighted(Clauses),
}

/// The clauses of a weighted threshold, each of whose weights sum to at least 1: built by
/// [`Threshold::weighted`] alone, so no clause is one no signers can meet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clauses(Vec<Vec<Weight>>);

impl Clauses {
    pub fn as_slice(&self) -> &[Vec<Weight>] {
        &self.0
    }
}

impl Threshold {
    /// The threshold a native body's primitive holds: a number, or a Base64 string of weights.
    pub(crate) fn read(primitive: &Primitive) -> Result<Self, Refusal> {
        if let Some(text) = bext::text(primitive) {
            let text = text.replace('s', "/");
            if text.contains(['k', 'v']) {
                return Err(Refusal::Unsupported("a nested weight map".to_owned()));
            }
            let clauses = text
                .split('a')
                .map(|clause| clause.split('c').map(Weight::parse).collect())
                .collect::<Result<Vec<Vec<Weight>>, Refusal>>()?;
            Self::weighted(clauses)
        } else {
            number::value(primitive).map(Self::Count)
        }
    }

    /// A weighted threshold whose clauses can each be met, as keripy demands, and whose weights
    /// have a common denominator of 64 bits in each clause; past that it is unsupported.
    pub fn weighted(clauses: Vec<Vec<Weight>>) -> Result<Self, Refusal> {
        if clauses.is_empty() || clauses.iter().any(Vec::is_empty) {
            return Err(Refusal::Malformed("an empty clause".to_owned()));
        }
        for clause in &clauses {
            if !reaches_one(clause, clause.iter()).ok_or_else(imprecise)? {
                return Err(Refusal::Invalid(
                    "a clause whose weights sum below 1".to_owned(),
                ));
            }
        }
        Ok(Self::Weighted(Clauses(clauses)))
    }

    /// The primitive keripy writes for this threshold.
    pub(crate) fn primitive(&self) -> Result<Primitive, Refusal> {
        match self {
            Self::Count(n) => number::primitive(*n),
            Self::Weighted(Clauses(clauses)) => {
                let text = clauses
                    .iter()
                    .map(|c| {
                        c.iter()
                            .map(|w| alloc::format!("{w}").replace('/', "s"))
                            .collect::<Vec<_>>()
                            .join("c")
                    })
                    .collect::<Vec<_>>()
                    .join("a");
                bext::primitive(&text)
            }
        }
    }

    /// How many keys the threshold weighs: a weighted threshold weighs one key per weight.
    pub fn size(&self) -> Option<usize> {
        match self {
            Self::Count(_) => None,
            Self::Weighted(Clauses(clauses)) => Some(clauses.iter().map(Vec::len).sum()),
        }
    }

    /// Whether the keys at the positions `signers` lists meet the threshold.
    pub fn met_by(&self, signers: &[usize]) -> bool {
        // A key counts once under however many codes it signs; keripy counts each code.
        let mut distinct = signers.to_vec();
        distinct.sort_unstable();
        distinct.dedup();
        match self {
            Self::Count(n) => *n > 0 && u128::try_from(distinct.len()).is_ok_and(|have| have >= *n),
            Self::Weighted(Clauses(clauses)) => {
                // One walk over the sorted signers, each clause taking those before its end.
                let mut rest = distinct.as_slice();
                let mut end = 0usize;
                clauses.iter().all(|clause| {
                    let first = end;
                    end += clause.len();
                    let (signing, later) = rest.split_at(rest.partition_point(|&s| s < end));
                    rest = later;
                    let weights = signing
                        .iter()
                        .filter_map(|&s| clause.get(s.checked_sub(first)?));
                    reaches_one(clause, weights) == Some(true)
                })
            }
        }
    }
}

/// Whether `weights`, some of `clause`'s, add up to at least 1; none when the clause's common
/// denominator does not fit 64 bits.
fn reaches_one<'w>(clause: &[Weight], weights: impl Iterator<Item = &'w Weight>) -> Option<bool> {
    let denominator = clause.iter().try_fold(1u64, |l, w| lcm(l, w.denominator))?;
    let total: u128 = weights
        .map(|w| u128::from(w.numerator) * u128::from(denominator / w.denominator))
        .sum();
    Some(total >= u128::from(denominator))
}

fn imprecise() -> Refusal {
    Refusal::Unsupported("weights past the crate's precision".to_owned())
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a.max(1) } else { gcd(b, a % b) }
}

fn lcm(a: u64, b: u64) -> Option<u64> {
    (a / gcd(a, b)).checked_mul(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weights(text: &[&str]) -> Vec<Weight> {
        text.iter().map(|w| Weight::parse(w).unwrap()).collect()
    }

    /// keripy's `[["1/2","1/2","1/2"],["1","1"]]` over 5 keys, as the key-state spec's example.
    #[test]
    fn every_clause_must_be_met() {
        let t = Threshold::weighted(alloc::vec![
            weights(&["1/2", "1/2", "1/2"]),
            weights(&["1", "1"])
        ])
        .unwrap();
        assert!(t.met_by(&[0, 1, 3]));
        assert!(!t.met_by(&[0, 1]));
        assert!(!t.met_by(&[0, 3, 4]));
        assert!(!t.met_by(&[0, 0, 3]), "a signer counted twice");
    }

    /// A weighted threshold is read back from the primitive written for it, 4,096 weights long as
    /// well as 3.
    #[test]
    fn a_weighted_threshold_round_trips_through_its_primitive() {
        for clause in [
            weights(&["1/2", "1/2", "1"]),
            weights(&alloc::vec!["1/2"; 4_096]),
        ] {
            let t = Threshold::weighted(alloc::vec![clause]).unwrap();
            assert_eq!(Threshold::read(&t.primitive().unwrap()), Ok(t));
        }
    }

    /// A clause whose weights sum below 1 is refused, as keripy refuses it: no signers meet it.
    #[test]
    fn a_clause_no_signers_meet_is_refused() {
        assert!(matches!(
            Threshold::weighted(alloc::vec![weights(&["1/2"])]),
            Err(Refusal::Invalid(_))
        ));
        assert!(matches!(
            Threshold::weighted(alloc::vec![weights(&["1", "1"]), weights(&["1/4", "1/4"])]),
            Err(Refusal::Invalid(_))
        ));
        assert!(matches!(
            Threshold::weighted(alloc::vec![]),
            Err(Refusal::Malformed(_))
        ));
        assert!(Threshold::weighted(alloc::vec![weights(&["1/2", "1/2"])]).is_ok());
    }

    /// Weights whose common denominator fits 64 bits in each clause are read, however large it is
    /// over all clauses together. Refused as unsupported: one clause past 64 bits, and a weight
    /// with a term past them; as malformed, a weight that is no fraction.
    #[test]
    fn weights_are_read_to_64_bits_in_each_clause() {
        let (first, second) = ("1/4294967311", "1/4294967357");
        let apart =
            Threshold::weighted(alloc::vec![weights(&["1", first]), weights(&["1", second])])
                .unwrap();
        assert!(apart.met_by(&[0, 2]));
        assert!(!apart.met_by(&[0, 1, 3]));
        assert_eq!(
            Threshold::weighted(alloc::vec![weights(&["1", first, second])]),
            Err(imprecise())
        );
        assert_eq!(Weight::parse("1/18446744073709551616"), Err(imprecise()));
        assert_eq!(Weight::parse("18446744073709551616"), Err(imprecise()));
        for text in ["1/", "/2", "-1", "1/2/4", ""] {
            assert!(
                matches!(Weight::parse(text), Err(Refusal::Malformed(_))),
                "{text:?}"
            );
        }
    }

    /// A count of 0 is met by no signature, as keripy's: an AID committing to it rotates no
    /// more.
    #[test]
    fn a_count_of_zero_is_never_met() {
        assert!(!Threshold::Count(0).met_by(&[]));
        assert!(!Threshold::Count(0).met_by(&[0, 1]));
        assert!(Threshold::Count(1).met_by(&[0]));
    }

    /// A key signing twice counts once toward a count: 2 signatures at one index do not meet a
    /// count of 2.
    #[test]
    fn a_signer_counts_once_toward_a_count() {
        assert!(!Threshold::Count(2).met_by(&[0, 0]));
        assert!(Threshold::Count(2).met_by(&[0, 1, 0]));
    }

    /// A weight of 1 is written whole and any other as a reduced fraction, as keripy writes them.
    #[test]
    fn whole_weights_are_written_whole() {
        assert_eq!(alloc::format!("{}", Weight::parse("1/1").unwrap()), "1");
        assert_eq!(alloc::format!("{}", Weight::parse("2/4").unwrap()), "1/2");
    }
}

//! A note's text: the fold of its batches, the same on every reader whatever order they came
//! in. Spec `notes`, "Every reader folds a note into the same text".

use std::collections::{BTreeMap, HashMap, HashSet};

use super::format::{Batch, BatchId, CharId, NoteRef, Span, Step, Style};

/// One visible character of a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Char {
    pub id: CharId,
    pub scalar: char,
    pub style: Style,
}

/// A note's text, folded.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Text {
    /// The visible characters, in order.
    pub chars: Vec<Char>,
    /// The greatest Lamport a step carries: a new step takes one more.
    pub max_lamport: u64,
}

/// Orders steps: newer is greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    lamport: u64,
    batch: BatchId,
    step: usize,
}

struct Run {
    batch: BatchId,
    first: u32,
    scalars: Vec<char>,
    parent: NoteRef,
    version: Version,
    style: Style,
}

struct Restyle<'a> {
    version: Version,
    attribute: Style,
    on: bool,
    spans: &'a [Span],
}

impl Text {
    pub fn as_string(&self) -> String {
        self.chars.iter().map(|c| c.scalar).collect()
    }

    /// Folds `batches`; a batch id met twice counts the first time only.
    pub fn fold<'a>(batches: impl IntoIterator<Item = &'a Batch>) -> Self {
        let parts = Parts::collect(batches);
        // A span reaches only the characters its batch has. Spans are merged before they are
        // taken apart into characters, so spans laid over one another cost no more than one.
        let end = |span: &Span| {
            span.to
                .min(parts.sizes.get(&span.batch).copied().unwrap_or(0))
        };
        let mut removed = Covered::default();
        let mut deleted: HashSet<CharId> = HashSet::new();
        for span in &parts.removals {
            let batch = span.batch;
            for (from, to) in removed.add(batch, span.from, end(span)) {
                deleted.extend((from..to).map(|index| CharId { batch, index }));
            }
        }
        // Each attribute of each character is a register of its own; the newest step on it wins,
        // so the steps are read newest first and a character keeps the first it meets.
        let mut restyles = parts.restyles;
        restyles.sort_by_key(|r| std::cmp::Reverse(r.version));
        let mut set: HashMap<u8, Covered> = HashMap::new();
        let mut registers: HashMap<CharId, HashMap<u8, bool>> = HashMap::new();
        for restyle in &restyles {
            let covered = set.entry(restyle.attribute.bits()).or_default();
            for span in restyle.spans {
                let batch = span.batch;
                for (from, to) in covered.add(batch, span.from, end(span)) {
                    for index in from..to {
                        registers
                            .entry(CharId { batch, index })
                            .or_default()
                            .insert(restyle.attribute.bits(), restyle.on);
                    }
                }
            }
        }
        let style_of = |id: &CharId, inserted: Style| {
            registers.get(id).map_or(inserted, |set| {
                set.iter().fold(inserted, |style, (&bits, &on)| {
                    Style::from_bits(bits).map_or(style, |attribute| style.with(attribute, on))
                })
            })
        };
        let mut children: HashMap<NoteRef, Vec<usize>> = HashMap::new();
        for (index, run) in parts.runs.iter().enumerate() {
            children.entry(run.parent).or_default().push(index);
        }
        for list in children.values_mut() {
            list.sort_by_key(|&index| std::cmp::Reverse(version_of(&parts.runs, index)));
        }
        Self {
            chars: walk(&parts.runs, &children, &deleted, style_of),
            max_lamport: parts.max_lamport,
        }
    }
}

/// The characters already reached, as ranges of indexes by batch, none touching another.
#[derive(Default)]
struct Covered(HashMap<BatchId, BTreeMap<u32, u32>>);

impl Covered {
    /// Covers `from..to` of `batch`, and returns the parts of it that were not covered.
    fn add(&mut self, batch: BatchId, from: u32, to: u32) -> Vec<(u32, u32)> {
        if from >= to {
            return Vec::new();
        }
        let ranges = self.0.entry(batch).or_default();
        let (mut start, mut end, mut next) = (from, to, from);
        let mut new = Vec::new();
        let touching: Vec<(u32, u32)> = ranges
            .range(..=to)
            .rev()
            .take_while(|(_, &held_end)| held_end >= from)
            .map(|(&s, &e)| (s, e))
            .collect();
        for &(held_start, held_end) in touching.iter().rev() {
            if held_start > next {
                new.push((next, held_start.min(to)));
            }
            next = next.max(held_end);
            start = start.min(held_start);
            end = end.max(held_end);
            ranges.remove(&held_start);
        }
        if next < to {
            new.push((next, to));
        }
        ranges.insert(start, end);
        new
    }
}

/// The steps of a note's batches, sorted by what they do.
struct Parts<'a> {
    runs: Vec<Run>,
    /// How many characters each batch inserted.
    sizes: HashMap<BatchId, u32>,
    removals: Vec<&'a Span>,
    restyles: Vec<Restyle<'a>>,
    max_lamport: u64,
}

impl<'a> Parts<'a> {
    fn collect(batches: impl IntoIterator<Item = &'a Batch>) -> Self {
        let mut parts = Parts {
            runs: Vec::new(),
            sizes: HashMap::new(),
            removals: Vec::new(),
            restyles: Vec::new(),
            max_lamport: 0,
        };
        for batch in batches {
            if parts.sizes.contains_key(&batch.id) {
                continue;
            }
            let mut next: u32 = 0;
            for (index, step) in batch.steps.iter().enumerate() {
                let version = |lamport| Version {
                    lamport,
                    batch: batch.id,
                    step: index,
                };
                match step {
                    Step::Insert {
                        lamport,
                        parent,
                        style,
                        text,
                    } => {
                        let scalars: Vec<char> = text.chars().collect();
                        let count = u32::try_from(scalars.len()).unwrap_or(u32::MAX);
                        parts.runs.push(Run {
                            batch: batch.id,
                            first: next,
                            scalars,
                            parent: *parent,
                            version: version(*lamport),
                            style: *style,
                        });
                        next = next.wrapping_add(count);
                        parts.max_lamport = parts.max_lamport.max(*lamport);
                    }
                    Step::Delete(spans) => parts.removals.extend(spans),
                    Step::Restyle {
                        lamport,
                        attribute,
                        on,
                        spans,
                    } => {
                        parts.restyles.push(Restyle {
                            version: version(*lamport),
                            attribute: *attribute,
                            on: *on,
                            spans,
                        });
                        parts.max_lamport = parts.max_lamport.max(*lamport);
                    }
                }
            }
            parts.sizes.insert(batch.id, next);
        }
        parts
    }
}

fn version_of(runs: &[Run], index: usize) -> Option<Version> {
    runs.get(index).map(|r| r.version)
}

/// Depth first from the start, newest child first. A character's next one in its own run is a
/// child too, with the run's version. A run whose parent never arrives, or sits in a cycle, is
/// reached from nothing and stays unseen.
fn walk(
    runs: &[Run],
    children: &HashMap<NoteRef, Vec<usize>>,
    deleted: &HashSet<CharId>,
    style_of: impl Fn(&CharId, Style) -> Style,
) -> Vec<Char> {
    let mut chars = Vec::new();
    let mut stack: Vec<(usize, usize)> = children
        .get(&NoteRef::Start)
        .map(|list| list.iter().rev().map(|&run| (run, 0)).collect())
        .unwrap_or_default();
    while let Some((index, offset)) = stack.pop() {
        let Some(run) = runs.get(index) else { continue };
        let Some(&scalar) = run.scalars.get(offset) else {
            continue;
        };
        let id = CharId {
            batch: run.batch,
            index: run
                .first
                .wrapping_add(u32::try_from(offset).unwrap_or(u32::MAX)),
        };
        if !deleted.contains(&id) {
            chars.push(Char {
                id,
                scalar,
                style: style_of(&id, run.style),
            });
        }
        let mut next = Vec::new();
        let mut continues = offset + 1 < run.scalars.len();
        for &child in children.get(&NoteRef::Char(id)).into_iter().flatten() {
            if continues && version_of(runs, child).is_some_and(|v| v < run.version) {
                next.push((index, offset + 1));
                continues = false;
            }
            next.push((child, 0));
        }
        if continues {
            next.push((index, offset + 1));
        }
        stack.extend(next.into_iter().rev());
    }
    chars
}

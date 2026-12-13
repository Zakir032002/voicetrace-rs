//! Reduce optional stimuli while preserving the evidence of a replayed early write.

use std::{collections::BTreeMap, fmt};

use serde::Serialize;
use vt_audit::Verdict;
use vt_trace::{Event, Outcome, Source};

use crate::{Comparison, Run, Timing, replay};

const FIELDS: [&str; 3] = [
    "stale_a1_after_interrupt_us",
    "wrong_stream_ack_after_write_us",
    "duplicate_ack_after_write_us",
];

#[derive(Debug)]
pub enum Error {
    Replay(crate::Error),
    UnsupportedBaseline,
    Normalize,
    InvalidEvidence,
    ChangedExport,
    NonDeterministicExport,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Replay(error) => write!(f, "{error}"),
            Self::UnsupportedBaseline => f.write_str(
                "shrink requires eager early_write before a qualifying acknowledgement and gated normal_release",
            ),
            Self::Normalize => f.write_str("could not normalize scenario"),
            Self::InvalidEvidence => f.write_str("invalid replay evidence"),
            Self::ChangedExport => f.write_str("exported scenario bytes changed"),
            Self::NonDeterministicExport => f.write_str("exported scenario produced different replay evidence"),
        }
    }
}

impl std::error::Error for Error {}

impl From<crate::Error> for Error {
    fn from(error: crate::Error) -> Self {
        Self::Replay(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Termination {
    OneMinimal,
    BudgetExhausted,
}

impl Termination {
    pub fn label(self) -> &'static str {
        match self {
            Self::OneMinimal => "one-minimal",
            Self::BudgetExhausted => "budget exhausted",
        }
    }

    pub fn minimality(self) -> &'static str {
        match self {
            Self::OneMinimal => "one-minimal",
            Self::BudgetExhausted => "unknown",
        }
    }
}

#[derive(Serialize)]
pub struct Stats {
    pub budget: usize,
    /// Unique candidate replays. Baseline and export verification are separate.
    pub attempts: usize,
    pub cache_hits: usize,
    pub original_input_count: usize,
    pub reduced_input_count: usize,
    pub removed: Vec<&'static str>,
    pub retained: Vec<&'static str>,
    pub termination: Termination,
    pub minimality: &'static str,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
pub struct Order {
    pub first_b_seq: Option<u64>,
    pub qualifying_ack_seq: Option<u64>,
}

#[derive(Serialize)]
pub struct Experiment {
    pub comparison: Comparison,
    pub eager_order: Order,
    pub gated_order: Order,
}

impl Experiment {
    pub fn from_comparison(comparison: Comparison) -> Result<Self, Error> {
        let eager_order = order(&comparison.eager, comparison.interrupt_at_us)?;
        let gated_order = order(&comparison.gated, comparison.interrupt_at_us)?;
        Ok(Self {
            comparison,
            eager_order,
            gated_order,
        })
    }

    fn replay(input: &[u8], seed: u64) -> Result<Self, Error> {
        Self::from_comparison(replay(input, seed)?)
    }

    fn signature(&self) -> Option<Signature> {
        let Comparison {
            eager,
            gated,
            added_wait_us,
            ..
        } = &self.comparison;
        let first_b = self.eager_order.first_b_seq?;
        let ack = self.eager_order.qualifying_ack_seq?;
        if eager.audit.verdict != Verdict::Fail
            || eager.audit.code != "early_write"
            || gated.audit.verdict != Verdict::Pass
            || gated.audit.code != "normal_release"
            || eager.audit.witness_seq != Some(first_b)
            || eager.audit.ack_seq != Some(ack)
            || first_b >= ack
            || self.gated_order.qualifying_ack_seq? >= self.gated_order.first_b_seq?
        {
            return None;
        }
        let exposure = eager.audit.early_by_us?;
        if exposure
            != eager
                .timing
                .qualifying_ack_us?
                .checked_sub(eager.timing.first_b_written_us?)?
        {
            return None;
        }
        eager.timing.ready_us?;
        eager.timing.clear_receipt_us?;
        gated.timing.ready_us?;
        gated.timing.clear_receipt_us?;
        Some(Signature {
            eager: eager.timing,
            gated: gated.timing,
            eager_outcome: eager.audit.session_outcome?,
            gated_outcome: gated.audit.session_outcome?,
            exposure,
            added_wait: (*added_wait_us)?,
        })
    }

    fn same_replay(&self, other: &Self) -> bool {
        let a = &self.comparison;
        let b = &other.comparison;
        let same_run = |a: &Run, b: &Run| {
            a.trace_sha256 == b.trace_sha256 && a.timing == b.timing && a.audit == b.audit
        };
        a.scenario_sha256 == b.scenario_sha256
            && a.seed == b.seed
            && a.interrupt_at_us == b.interrupt_at_us
            && a.added_wait_us == b.added_wait_us
            && self.eager_order == other.eager_order
            && self.gated_order == other.gated_order
            && same_run(&a.eager, &b.eager)
            && same_run(&a.gated, &b.gated)
    }
}

fn order(run: &Run, interrupt_at_us: u64) -> Result<Order, Error> {
    let trace = vt_trace::read(run.trace.as_slice()).map_err(|_| Error::InvalidEvidence)?;
    let rows = trace.rows();
    let first_b = rows.iter().find(|row| row.event == Event::FirstBWritten);
    let mut ack = None;
    if let Some(receipt) = rows.iter().find(|row| row.event == Event::ClearWritten) {
        let deadline = receipt
            .us
            .checked_add(trace.header().deadline_us)
            .ok_or(Error::InvalidEvidence)?;
        ack = rows.iter().find(|row| {
            row.event == Event::ClearAckRx && row.seq > receipt.seq && row.us < deadline
        });
    }
    if first_b.and_then(|row| row.us.checked_sub(interrupt_at_us)) != run.timing.first_b_written_us
        || ack.and_then(|row| row.us.checked_sub(interrupt_at_us)) != run.timing.qualifying_ack_us
    {
        return Err(Error::InvalidEvidence);
    }
    Ok(Order {
        first_b_seq: first_b.map(|row| row.seq),
        qualifying_ack_seq: ack.map(|row| row.seq),
    })
}

#[derive(Eq, PartialEq)]
struct Signature {
    eager: Timing,
    gated: Timing,
    eager_outcome: Outcome,
    gated_outcome: Outcome,
    exposure: u64,
    added_wait: u64,
}

#[derive(Serialize)]
pub struct Finding {
    pub version: u32,
    pub source: Source,
    pub seed: u64,
    pub stats: Stats,
    pub original: Experiment,
    pub reduced: Experiment,
    pub reproduction: String,
}

pub struct Reduction {
    original: Vec<u8>,
    reduced: Vec<u8>,
    seed: u64,
    stats: Stats,
    original_replay: Experiment,
    reduced_replay: Option<Experiment>,
}

impl Reduction {
    pub fn original_bytes(&self) -> &[u8] {
        &self.original
    }

    pub fn reduced_bytes(&self) -> &[u8] {
        &self.reduced
    }

    /// Verify fresh experiments read from the exported scenario bytes.
    pub fn verify_exports(self, original: &[u8], reduced: &[u8]) -> Result<Finding, Error> {
        if self.original != original || self.reduced != reduced {
            return Err(Error::ChangedExport);
        }
        let original = Experiment::replay(original, self.seed)?;
        let reduced = Experiment::replay(reduced, self.seed)?;
        let reference = self
            .reduced_replay
            .as_ref()
            .unwrap_or(&self.original_replay);
        if !original.same_replay(&self.original_replay) || !reduced.same_replay(reference) {
            return Err(Error::NonDeterministicExport);
        }
        Ok(Finding {
            version: 1,
            source: Source::Synthetic,
            seed: self.seed,
            stats: self.stats,
            original,
            reduced,
            reproduction: format!(
                "cargo run --locked -p vt -- replay reduced.toml --out rerun --seed {}",
                self.seed
            ),
        })
    }
}

pub fn reduce(input: &[u8], seed: u64, budget: usize) -> Result<Reduction, Error> {
    let original_replay = Experiment::replay(input, seed)?;
    let signature = original_replay
        .signature()
        .ok_or(Error::UnsupportedBaseline)?;
    let text = std::str::from_utf8(input).map_err(|_| Error::Normalize)?;
    let table: toml::Table = toml::from_str(text).map_err(|_| Error::Normalize)?;
    let initial = FIELDS
        .iter()
        .enumerate()
        .filter(|(_, name)| table.contains_key(**name))
        .fold(0, |mask, (index, _)| mask | (1 << index));
    let mut candidates = Candidates {
        table: &table,
        seed,
        budget,
        attempts: 0,
        cache_hits: 0,
        signature: &signature,
        cache: BTreeMap::new(),
    };
    let (best, termination) = minimize(initial, |mask| candidates.evaluate(mask))?;
    let (reduced, reduced_replay) = if best == initial {
        (input.to_vec(), None)
    } else {
        let text = candidate(&table, best)?;
        let experiment = candidates
            .cache
            .remove(&(seed, text.clone()))
            .flatten()
            .ok_or(Error::InvalidEvidence)?;
        (text.into_bytes(), Some(experiment))
    };
    let names = |mask: u8| {
        bits(mask)
            .map(|bit| FIELDS[bit.trailing_zeros() as usize])
            .collect()
    };
    Ok(Reduction {
        original: input.to_vec(),
        reduced,
        seed,
        original_replay,
        reduced_replay,
        stats: Stats {
            budget,
            attempts: candidates.attempts,
            cache_hits: candidates.cache_hits,
            original_input_count: initial.count_ones() as usize,
            reduced_input_count: best.count_ones() as usize,
            removed: names(initial & !best),
            retained: names(best),
            termination,
            minimality: termination.minimality(),
        },
    })
}

fn bits(mask: u8) -> impl Iterator<Item = u8> {
    (0..FIELDS.len())
        .map(|index| 1 << index)
        .filter(move |bit| mask & bit != 0)
}

fn candidate(table: &toml::Table, mask: u8) -> Result<String, Error> {
    let mut table = table.clone();
    for (index, name) in FIELDS.iter().enumerate() {
        if mask & (1 << index) == 0 {
            table.remove(*name);
        }
    }
    toml::to_string(&table).map_err(|_| Error::Normalize)
}

struct Candidates<'a> {
    table: &'a toml::Table,
    seed: u64,
    budget: usize,
    attempts: usize,
    cache_hits: usize,
    signature: &'a Signature,
    cache: BTreeMap<(u64, String), Option<Experiment>>,
}

enum Trial {
    KeepsFailure,
    Reject,
    OutOfBudget,
}

impl Candidates<'_> {
    fn evaluate(&mut self, mask: u8) -> Result<Trial, Error> {
        let key = (self.seed, candidate(self.table, mask)?);
        if let Some(previous) = self.cache.get(&key) {
            self.cache_hits += 1;
            return Ok(if previous.is_some() {
                Trial::KeepsFailure
            } else {
                Trial::Reject
            });
        }
        if self.attempts == self.budget {
            return Ok(Trial::OutOfBudget);
        }
        self.attempts += 1;
        let accepted = match Experiment::replay(key.1.as_bytes(), self.seed) {
            Ok(experiment) => {
                (experiment.signature().as_ref() == Some(self.signature)).then_some(experiment)
            }
            Err(Error::Replay(
                crate::Error::InvalidScenario
                | crate::Error::ScenarioTooLarge
                | crate::Error::InvalidTiming
                | crate::Error::TickOverflow,
            )) => None,
            Err(error) => return Err(error),
        };
        let result = if accepted.is_some() {
            Trial::KeepsFailure
        } else {
            Trial::Reject
        };
        self.cache.insert(key, accepted);
        Ok(result)
    }
}

/// Try contiguous groups in field order, then prove one-minimality with single
/// deletions. Every successful deletion restarts checks on the smaller case.
fn minimize(
    mut best: u8,
    mut evaluate: impl FnMut(u8) -> Result<Trial, Error>,
) -> Result<(u8, Termination), Error> {
    let mut groups = 1;
    loop {
        let retained: Vec<_> = bits(best).collect();
        let width = retained.len().div_ceil(groups);
        if width <= 1 {
            break;
        }
        let mut removed = false;
        for group in retained.chunks(width).filter(|group| group.len() > 1) {
            let trial = best & !group.iter().fold(0, |mask, bit| mask | bit);
            match evaluate(trial)? {
                Trial::KeepsFailure => {
                    best = trial;
                    removed = true;
                    break;
                }
                Trial::Reject => {}
                Trial::OutOfBudget => return Ok((best, Termination::BudgetExhausted)),
            }
        }
        groups = if removed { 1 } else { groups * 2 };
    }

    'restart: loop {
        for bit in bits(best) {
            let trial = best & !bit;
            match evaluate(trial)? {
                Trial::KeepsFailure => {
                    best = trial;
                    continue 'restart;
                }
                Trial::Reject => {}
                Trial::OutOfBudget => return Ok((best, Termination::BudgetExhausted)),
            }
        }
        return Ok((best, Termination::OneMinimal));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletion_evaluates_groups_and_retains_an_essential_input() {
        let mut tested = Vec::new();
        let result = minimize(0b111, |trial| {
            tested.push(trial);
            Ok(if trial & 0b010 != 0 {
                Trial::KeepsFailure
            } else {
                Trial::Reject
            })
        })
        .unwrap();
        assert_eq!(result, (0b010, Termination::OneMinimal));
        assert_eq!(tested.first(), Some(&0));
        assert_eq!(tested.last(), Some(&0));
    }

    #[test]
    fn exhausted_budget_keeps_the_last_verified_candidate() {
        let mut attempts = 0;
        let result = minimize(0b111, |trial| {
            attempts += 1;
            Ok(if attempts > 3 {
                Trial::OutOfBudget
            } else if trial.count_ones() >= 2 {
                Trial::KeepsFailure
            } else {
                Trial::Reject
            })
        })
        .unwrap();
        assert_eq!(result, (0b110, Termination::BudgetExhausted));
    }

    #[test]
    fn normalized_candidates_are_cached_by_input_and_seed() {
        let input = include_bytes!("../../../fixtures/noisy.toml");
        let original = Experiment::replay(input, 42).unwrap();
        let signature = original.signature().unwrap();
        let table: toml::Table = toml::from_str(std::str::from_utf8(input).unwrap()).unwrap();
        let mut candidates = Candidates {
            table: &table,
            seed: 42,
            budget: 2,
            attempts: 0,
            cache_hits: 0,
            signature: &signature,
            cache: BTreeMap::new(),
        };
        assert!(matches!(
            candidates.evaluate(0).unwrap(),
            Trial::KeepsFailure
        ));
        assert!(matches!(
            candidates.evaluate(0).unwrap(),
            Trial::KeepsFailure
        ));
        candidates.seed = 43;
        assert!(matches!(
            candidates.evaluate(0).unwrap(),
            Trial::KeepsFailure
        ));
        assert!(matches!(
            candidates.evaluate(1).unwrap(),
            Trial::OutOfBudget
        ));
        assert_eq!((candidates.attempts, candidates.cache_hits), (2, 1));
    }
}

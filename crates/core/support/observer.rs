//! Offline oracle over input order, synthetic writes, and timeout effects.
//! It uses the complete input schedule to calculate the required release event.

use super::{CONNECTION, Observation};
use vt_core::{CLEAR_DEADLINE_US, Effect, Event, Policy, Tick, Turn};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Ok,
    Risk,
    Hold,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Risk => "risk",
            Self::Hold => "hold",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Progress {
    OnTime,
    Stuck,
    WrongEvent,
    NoReleaseDue,
    UnexpectedRelease,
}

#[derive(Debug)]
pub struct Checks {
    pub safe: bool,
    pub progress: Progress,
    pub b_starts: usize,
    pub expected_timeout: Option<Tick>,
    pub timeouts: Vec<Tick>,
}

impl Checks {
    pub fn verdict(&self) -> Result<Verdict, String> {
        if self.b_starts > 1 {
            return Err(format!(
                "{} observed B writes, expected at most one",
                self.b_starts
            ));
        }
        if self.timeouts.as_slice() != self.expected_timeout.as_slice() {
            return Err(format!(
                "expected timeout {:?}, observed {:?}",
                self.expected_timeout, self.timeouts,
            ));
        }
        match self.progress {
            Progress::OnTime if self.safe => Ok(Verdict::Ok),
            Progress::OnTime => Ok(Verdict::Risk),
            Progress::NoReleaseDue if self.expected_timeout.is_some() => Ok(Verdict::Hold),
            _ => Err(format!("B progress: {:?}", self.progress)),
        }
    }
}

pub fn inspect(policy: Policy, observations: &[Observation]) -> Checks {
    let inputs = observations
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            Observation::Input(input) => Some((index, *input)),
            _ => None,
        });
    let interrupt = inputs
        .clone()
        .take_while(|(_, input)| input.event != Event::Close)
        .find(|(_, input)| input.event == Event::Interrupt);
    let after_interrupt = inputs
        .clone()
        .filter(|(index, _)| interrupt.is_some_and(|(interruption, _)| *index > interruption));
    let until_close = after_interrupt
        .clone()
        .take_while(|(_, input)| input.event != Event::Close);
    let receipt = until_close
        .clone()
        .take_while(|(_, input)| input.event != Event::ClearWriteFailed)
        .find(|(_, input)| input.event == Event::ClearWritten);
    let deadline = receipt.map(|(_, input)| {
        // The trace contains only accepted events. Overflow was rejected by the driver.
        Tick(
            input
                .at
                .0
                .checked_add(CLEAR_DEADLINE_US)
                .expect("accepted write deadline"),
        )
    });
    let confirmed = until_close.clone().find(|(index, input)| {
        receipt.is_some_and(|(write, _)| *index > write)
            && deadline.is_some_and(|deadline| input.at < deadline)
            && input.event == Event::ClearedAudio(CONNECTION)
    });
    let expected_timeout = deadline.filter(|&deadline| {
        confirmed.is_none()
            && after_interrupt
                .clone()
                .find(|(_, input)| input.event == Event::Close || input.at >= deadline)
                .is_some_and(|(_, input)| input.at >= deadline)
    });
    let ready = until_close
        .filter(|(_, input)| {
            confirmed.is_some() || deadline.is_none_or(|deadline| input.at < deadline)
        })
        .find(|(_, input)| input.event == Event::ReplyReady(Turn::B));

    // The later input position determines the release, even for equal ticks.
    let trigger = receipt.zip(ready).and_then(|(write, ready)| {
        let after_write_and_ready = if write.0 > ready.0 { write } else { ready };
        match policy {
            Policy::Eager => Some(after_write_and_ready),
            Policy::Gated => confirmed.map(|ack| {
                if ack.0 > after_write_and_ready.0 {
                    ack
                } else {
                    after_write_and_ready
                }
            }),
        }
    });

    let mut safe = true;
    let mut b_starts = 0;
    let mut timeouts = Vec::new();
    let mut latest_input = None;
    let mut first_write = None;
    for (index, entry) in observations.iter().enumerate() {
        match *entry {
            Observation::Input(_) => latest_input = Some(index),
            Observation::Effect(output) if output.effect == Effect::ClearTimeout => {
                timeouts.push(output.at);
            }
            Observation::BWritten(at) => {
                b_starts += 1;
                first_write.get_or_insert((latest_input, at));
                safe &= confirmed.is_some_and(|(ack, _)| ack < index);
            }
            Observation::Effect(_) => {}
        }
    }
    let progress = match (trigger, first_write) {
        (Some((index, input)), Some((source, at))) if source == Some(index) && at == input.at => {
            Progress::OnTime
        }
        (Some(_), Some(_)) => Progress::WrongEvent,
        (Some(_), None) => Progress::Stuck,
        (None, Some(_)) => Progress::UnexpectedRelease,
        (None, None) => Progress::NoReleaseDue,
    };

    Checks {
        safe,
        progress,
        b_starts,
        expected_timeout,
        timeouts,
    }
}

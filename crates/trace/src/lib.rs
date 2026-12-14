//! Bounded, allowlisted observations and the independent JSONL v1 codec.

pub mod peer;

use std::{
    fmt,
    io::{self, BufRead, BufReader, Read, Write},
    num::NonZeroU64,
};

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

pub const DEADLINE_US: u64 = 120_000;
pub const MAX_EVENTS: usize = 4096;
pub const MAX_LINE_BYTES: usize = 4096;
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Synthetic,
    Loopback,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Policy {
    Gated,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Clock {
    Us,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Stream {
    S1,
}

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    version: u32,
    pub source: Source,
    policy: Policy,
    clock: Clock,
    pub deadline_us: u64,
    generation: NonZeroU64,
    stream: Stream,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    build_revision: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    SessionStarted,
    A1Written,
    A1Played,
    Interrupt,
    ClearRequested,
    ClearWritten,
    ReadyB,
    ClearAckRx,
    OtherStreamAckRx,
    StaleA1,
    IgnoredMarker,
    StartB,
    FirstBWritten,
    B1Written,
    B1Played,
    StopWritten,
    PeerClosed,
    ClearTimeout,
    ClearWriteUnknown,
    BWriteUnknown,
    SessionEnd,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Disconnected,
    InvalidInput,
    SocketReadFailed,
    StartTimeout,
    SessionTimeout,
    FrameLimit,
    ClearWriteFailed,
    ClearTimeout,
    AudioWriteFailed,
    MarkerWriteFailed,
    MarkerTimeout,
    StopWriteFailed,
    ShutdownTimeout,
    CloseHandshakeFailed,
    CoreError,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteFailure {
    WriteDeadline,
    SendOrFlushFailed,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub seq: u64,
    pub us: u64,
    pub event: Event,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub outcome: Option<Outcome>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub deadline_at_us: Option<u64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    reason: Option<WriteFailure>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Footer {
    rows: usize,
    dropped: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Line {
    Header(Header),
    Event(Row),
    Footer(Footer),
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OutputLine<'a> {
    Header(&'a Header),
    Event(&'a Row),
    Footer(&'a Footer),
}

pub struct Trace {
    header: Header,
    rows: Vec<Row>,
    dropped: u64,
}

impl Trace {
    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Write compact UTF-8 lines, hashing the actual serialized bytes.
    pub fn write(&self, mut writer: impl Write) -> io::Result<()> {
        let mut digest = Sha256::new();
        let lines = std::iter::once(OutputLine::Header(&self.header))
            .chain(self.rows.iter().map(OutputLine::Event));
        for line in lines {
            let mut bytes = serde_json::to_vec(&line)?;
            bytes.push(b'\n');
            digest.update(&bytes);
            writer.write_all(&bytes)?;
        }
        let footer = Footer {
            rows: self.rows.len(),
            dropped: self.dropped,
            sha256: format!("{:x}", digest.finalize()),
        };
        serde_json::to_writer(&mut writer, &OutputLine::Footer(&footer))?;
        writer.write_all(b"\n")
    }
}

/// Keeps a prefix when full. Losing any record prevents an audit pass.
pub struct Recorder {
    trace: Trace,
    capacity: usize,
}

impl Recorder {
    pub fn new(source: Source, generation: NonZeroU64, capacity: usize) -> Self {
        let capacity = capacity.min(MAX_EVENTS);
        Self {
            trace: Trace {
                header: Header {
                    version: 1,
                    source,
                    policy: Policy::Gated,
                    clock: Clock::Us,
                    deadline_us: DEADLINE_US,
                    generation,
                    stream: Stream::S1,
                    build_revision: None,
                },
                rows: Vec::with_capacity(capacity),
                dropped: 0,
            },
            capacity,
        }
    }

    pub fn observe(&mut self, us: u64, event: Event) {
        self.append(us, event, None, None, None);
    }

    pub fn timeout(&mut self, observed_us: u64, deadline_at_us: u64) {
        self.append(
            observed_us,
            Event::ClearTimeout,
            None,
            Some(deadline_at_us),
            None,
        );
    }

    pub fn write_unknown(&mut self, us: u64, event: Event, reason: WriteFailure) {
        self.append(us, event, None, None, Some(reason));
    }

    pub fn finish(mut self, us: u64, outcome: Outcome) -> Trace {
        self.append(us, Event::SessionEnd, Some(outcome), None, None);
        self.trace
    }

    fn append(
        &mut self,
        us: u64,
        event: Event,
        outcome: Option<Outcome>,
        deadline_at_us: Option<u64>,
        reason: Option<WriteFailure>,
    ) {
        if self.trace.rows.len() == self.capacity {
            self.trace.dropped = self.trace.dropped.saturating_add(1);
            return;
        }
        let seq = self.trace.rows.len() as u64 + 1;
        self.trace.rows.push(Row {
            seq,
            us,
            event,
            outcome,
            deadline_at_us,
            reason,
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvalidTrace {
    ReadFailed,
    LineTooLong,
    FileTooLarge,
    TooManyEvents,
    MissingHeader,
    MissingFooter,
    MissingEnd,
    MalformedLine,
    UnsupportedVersion,
    InvalidHeader,
    InvalidEvent,
    SequenceGap,
    TimeReversed,
    RowCount,
    BadDigest,
    DroppedRecords,
    TrailingData,
}

impl InvalidTrace {
    pub const fn code(self) -> &'static str {
        match self {
            Self::ReadFailed => "read_failed",
            Self::LineTooLong => "line_too_long",
            Self::FileTooLarge => "file_too_large",
            Self::TooManyEvents => "too_many_events",
            Self::MissingHeader => "missing_header",
            Self::MissingFooter => "missing_footer",
            Self::MissingEnd => "missing_end",
            Self::MalformedLine => "malformed_line",
            Self::UnsupportedVersion => "unsupported_version",
            Self::InvalidHeader => "invalid_header",
            Self::InvalidEvent => "invalid_event",
            Self::SequenceGap => "sequence_gap",
            Self::TimeReversed => "time_reversed",
            Self::RowCount => "row_count",
            Self::BadDigest => "bad_digest",
            Self::DroppedRecords => "dropped_records",
            Self::TrailingData => "trailing_data",
        }
    }
}

impl fmt::Display for InvalidTrace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for InvalidTrace {}

/// Validate the entire stream, including the footer, before exposing observations.
pub fn read(reader: impl Read) -> Result<Trace, InvalidTrace> {
    use InvalidTrace as Invalid;
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::with_capacity(MAX_LINE_BYTES + 1);
    let mut bytes_read = 0;
    let mut digest = Sha256::new();
    let Some(Line::Header(header)) = read_line(&mut reader, &mut buffer, &mut bytes_read)? else {
        return Err(Invalid::MissingHeader);
    };
    if header.version != 1 {
        return Err(Invalid::UnsupportedVersion);
    }
    if header.deadline_us != DEADLINE_US
        || header.build_revision.as_ref().is_some_and(|value| {
            !matches!(value.len(), 40 | 64) || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Err(Invalid::InvalidHeader);
    }
    digest.update(&buffer);

    let mut rows: Vec<Row> = Vec::new();
    let footer = loop {
        match read_line(&mut reader, &mut buffer, &mut bytes_read)? {
            Some(Line::Footer(footer)) => break footer,
            Some(Line::Event(row)) => {
                if rows.len() == MAX_EVENTS {
                    return Err(Invalid::TooManyEvents);
                }
                if row.seq != rows.len() as u64 + 1 {
                    return Err(Invalid::SequenceGap);
                }
                if rows.last().is_some_and(|last| last.us > row.us) {
                    return Err(Invalid::TimeReversed);
                }
                if (row.event == Event::SessionStarted) != rows.is_empty()
                    || (rows.is_empty() && row.us != 0)
                    || rows
                        .last()
                        .is_some_and(|last| last.event == Event::SessionEnd)
                    || (row.event == Event::SessionEnd) != row.outcome.is_some()
                    || (row.event != Event::ClearTimeout && row.deadline_at_us.is_some())
                    || row.deadline_at_us.is_some_and(|deadline| deadline > row.us)
                    || (!matches!(row.event, Event::BWriteUnknown | Event::ClearWriteUnknown)
                        && row.reason.is_some())
                {
                    return Err(Invalid::InvalidEvent);
                }
                digest.update(&buffer);
                rows.push(row);
            }
            Some(Line::Header(_)) => return Err(Invalid::MalformedLine),
            None => return Err(Invalid::MissingFooter),
        }
    };
    if !reader
        .fill_buf()
        .map_err(|_| Invalid::ReadFailed)?
        .is_empty()
    {
        return Err(Invalid::TrailingData);
    }
    if footer.rows != rows.len() {
        return Err(Invalid::RowCount);
    }
    if footer.sha256 != format!("{:x}", digest.finalize()) {
        return Err(Invalid::BadDigest);
    }
    if footer.dropped != 0 {
        return Err(Invalid::DroppedRecords);
    }
    if rows.last().is_none_or(|row| row.event != Event::SessionEnd) {
        return Err(Invalid::MissingEnd);
    }
    Ok(Trace {
        header,
        rows,
        dropped: 0,
    })
}

fn read_line(
    reader: &mut impl BufRead,
    buffer: &mut Vec<u8>,
    total: &mut usize,
) -> Result<Option<Line>, InvalidTrace> {
    use InvalidTrace as Invalid;
    buffer.clear();
    let count = reader
        .take((MAX_LINE_BYTES + 1) as u64)
        .read_until(b'\n', buffer)
        .map_err(|_| Invalid::ReadFailed)?;
    if count == 0 {
        return Ok(None);
    }
    *total += count;
    if *total > MAX_FILE_BYTES {
        return Err(Invalid::FileTooLarge);
    }
    if count > MAX_LINE_BYTES {
        return Err(Invalid::LineTooLong);
    }
    if buffer.last() != Some(&b'\n') || buffer.ends_with(b"\r\n") {
        return Err(Invalid::MalformedLine);
    }
    serde_json::from_slice(buffer)
        .map(Some)
        .map_err(|_| Invalid::MalformedLine)
}

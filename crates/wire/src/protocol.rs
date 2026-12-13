use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

use crate::audio::{CONTENT_TYPE, SAMPLE_RATE};

pub const MAX_FRAME_BYTES: usize = 64 * 1024;
const MAX_AUDIO_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolError {
    MalformedText,
    UnsupportedFormat,
    InvalidStream,
    InvalidMedia,
    InvalidAudio,
    ExpectedStart,
    DuplicateStart,
    BinaryFrame,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum Incoming {
    Start {
        #[serde(rename = "sequenceNumber")]
        _sequence_number: u64,
        start: Start,
    },
    Media {
        #[serde(rename = "sequenceNumber")]
        _sequence_number: u64,
        #[serde(rename = "streamId")]
        stream_id: String,
        media: Media,
    },
    PlayedStream {
        name: String,
        #[serde(rename = "streamId")]
        stream_id: Option<String>,
    },
    ClearedAudio {
        #[serde(rename = "streamId")]
        stream_id: String,
    },
    Dtmf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    #[serde(rename = "callId")]
    _call_id: String,
    pub stream_id: String,
    #[serde(rename = "accountId")]
    _account_id: String,
    tracks: Vec<String>,
    media_format: Format,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Format {
    encoding: String,
    sample_rate: u32,
}

#[derive(Deserialize)]
pub struct Media {
    track: String,
    timestamp: String,
    #[serde(rename = "chunk")]
    _chunk: u64,
    payload: String,
}

pub fn parse(text: &str) -> Result<Incoming, ProtocolError> {
    serde_json::from_str(text).map_err(|_| ProtocolError::MalformedText)
}

impl Start {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.stream_id.trim().is_empty() || self.stream_id.len() > 256 {
            return Err(ProtocolError::InvalidStream);
        }
        if self.media_format.encoding != CONTENT_TYPE
            || self.media_format.sample_rate != SAMPLE_RATE
            || !self.tracks.iter().any(|track| track == "inbound")
        {
            return Err(ProtocolError::UnsupportedFormat);
        }
        Ok(())
    }
}

impl Media {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.track != "inbound" || self.timestamp.parse::<u64>().is_err() {
            return Err(ProtocolError::InvalidMedia);
        }
        if self.payload.is_empty() || self.payload.len() > MAX_AUDIO_BYTES.div_ceil(3) * 4 {
            return Err(ProtocolError::InvalidAudio);
        }
        let bytes = STANDARD
            .decode(&self.payload)
            .map_err(|_| ProtocolError::InvalidAudio)?;
        if bytes.is_empty() || bytes.len() > MAX_AUDIO_BYTES {
            return Err(ProtocolError::InvalidAudio);
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Command<'a> {
    PlayAudio {
        stream_id: &'a str,
        media: Audio<'a>,
    },
    Checkpoint {
        stream_id: &'a str,
        name: &'static str,
    },
    ClearAudio {
        stream_id: &'a str,
    },
    Stop {
        stream_id: &'a str,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Audio<'a> {
    pub payload: &'a str,
    pub content_type: &'static str,
    pub sample_rate: u32,
}

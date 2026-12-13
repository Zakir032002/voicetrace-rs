use std::num::NonZeroU64;

use sha2::{Digest, Sha256};
use vt_trace::{Event, InvalidTrace, Outcome, Recorder, Source, read};

const HEADER: &str = r#"{"kind":"header","version":1,"source":"synthetic","policy":"gated","clock":"us","deadline_us":120000,"generation":1,"stream":"s1"}"#;
const BEGIN: &str = r#"{"kind":"event","seq":1,"us":0,"event":"session_started"}"#;
const END: &str =
    r#"{"kind":"event","seq":2,"us":1,"event":"session_end","outcome":"disconnected"}"#;

fn encode(header: &str, rows: &[&str]) -> Vec<u8> {
    let mut body = format!("{header}\n{}\n", rows.join("\n")).into_bytes();
    let footer = format!(
        "{{\"kind\":\"footer\",\"rows\":{},\"dropped\":0,\"sha256\":\"{:x}\"}}\n",
        rows.len(),
        Sha256::digest(&body),
    );
    body.extend_from_slice(footer.as_bytes());
    body
}

fn rejects(bytes: &[u8], error: InvalidTrace) {
    assert_eq!(read(bytes).err(), Some(error));
}

#[test]
fn verifies_exact_bytes_instead_of_reserialized_json() {
    let padded_begin = format!("{BEGIN}  ");
    let correctly_hashed = encode(HEADER, &[&padded_begin, END]);
    assert!(read(correctly_hashed.as_slice()).is_ok());

    let whitespace_edited = String::from_utf8(correctly_hashed)
        .unwrap()
        .replacen("  \n", "\n", 1);
    rejects(whitespace_edited.as_bytes(), InvalidTrace::BadDigest);
}

#[test]
fn rejects_unsupported_header_and_invalid_fields() {
    let version = HEADER.replace("\"version\":1", "\"version\":2");
    rejects(
        &encode(&version, &[BEGIN, END]),
        InvalidTrace::UnsupportedVersion,
    );
    for header in [
        HEADER.replace("\"version\":1", "\"version\":1,\"version\":1"),
        HEADER.replace(
            "\"kind\":\"header\"",
            "\"kind\":\"header\",\"kind\":\"header\"",
        ),
        HEADER.replace("\"generation\":1", "\"generation\":0"),
        HEADER.replace("\"stream\":\"s1\"", "\"stream\":\"s2\""),
    ] {
        rejects(&encode(&header, &[BEGIN, END]), InvalidTrace::MalformedLine);
    }
    let revision = HEADER.replace(
        "\"stream\":\"s1\"",
        "\"stream\":\"s1\",\"build_revision\":\"private-canary-not-a-commit\"",
    );
    rejects(
        &encode(&revision, &[BEGIN, END]),
        InvalidTrace::InvalidHeader,
    );
}

#[test]
fn rejects_duplicate_unknown_and_invalid_numeric_fields() {
    for row in [
        END.replace("\"us\":1", "\"us\":1,\"us\":1"),
        END.replace("\"us\":1", "\"us\":-1"),
        END.replace("\"us\":1", "\"us\":1e999"),
        END.replace("\"us\":1", "\"us\":18446744073709551616"),
        END.replace("\"us\":1", "\"us\":1,\"private\":\"opaque\""),
        END.replace("\"session_end\"", "\"opaque_event\""),
        END.replace("\"disconnected\"", "null"),
    ] {
        rejects(&encode(HEADER, &[BEGIN, &row]), InvalidTrace::MalformedLine);
    }
    let original = String::from_utf8(encode(HEADER, &[BEGIN, END])).unwrap();
    let duplicate = original.replace("\"rows\":2", "\"rows\":2,\"rows\":2");
    rejects(duplicate.as_bytes(), InvalidTrace::MalformedLine);
}

#[test]
fn rejects_reversed_time_and_impossible_logical_deadline() {
    let observation = r#"{"kind":"event","seq":2,"us":2,"event":"a1_written"}"#;
    let end = END.replace("\"seq\":2", "\"seq\":3");
    rejects(
        &encode(HEADER, &[BEGIN, observation, &end]),
        InvalidTrace::TimeReversed,
    );
    let impossible_timeout =
        r#"{"kind":"event","seq":2,"us":50,"event":"clear_timeout","deadline_at_us":51}"#;
    rejects(
        &encode(HEADER, &[BEGIN, impossible_timeout, &end]),
        InvalidTrace::InvalidEvent,
    );
}

#[test]
fn bounds_lines_total_bytes_and_event_count() {
    let long = " ".repeat(vt_trace::MAX_LINE_BYTES);
    rejects(
        &encode(HEADER, &[BEGIN, &long, END]),
        InvalidTrace::LineTooLong,
    );
    let padded: Vec<_> = (2..600)
        .map(|seq| {
            let mut line =
                format!(r#"{{"kind":"event","seq":{seq},"us":1,"event":"clear_ack_rx"}}"#);
            line.push_str(&" ".repeat(vt_trace::MAX_LINE_BYTES - line.len() - 1));
            line
        })
        .collect();
    let mut rows = vec![BEGIN];
    rows.extend(padded.iter().map(String::as_str));
    rejects(&encode(HEADER, &rows), InvalidTrace::FileTooLarge);

    let repeated: Vec<_> = (2..=vt_trace::MAX_EVENTS + 1)
        .map(|seq| format!(r#"{{"kind":"event","seq":{seq},"us":1,"event":"clear_ack_rx"}}"#))
        .collect();
    let mut rows = vec![BEGIN];
    rows.extend(repeated.iter().map(String::as_str));
    rejects(&encode(HEADER, &rows), InvalidTrace::TooManyEvents);
}

#[test]
fn rejects_missing_end_trailing_bytes_and_missing_final_lf() {
    rejects(&encode(HEADER, &[BEGIN]), InvalidTrace::MissingEnd);
    let clean = encode(HEADER, &[BEGIN, END]);
    for suffix in [b"\n".as_slice(), b"{}".as_slice(), b"garbage".as_slice()] {
        rejects(
            &[clean.as_slice(), suffix].concat(),
            InvalidTrace::TrailingData,
        );
    }
    rejects(&clean[..clean.len() - 1], InvalidTrace::MalformedLine);
}

#[test]
fn a_full_recorder_keeps_a_prefix_and_counts_every_drop() {
    let mut recorder = Recorder::new(Source::Loopback, NonZeroU64::MIN, 2);
    recorder.observe(0, Event::SessionStarted);
    recorder.observe(5, Event::ClearAckRx);
    recorder.observe(5, Event::ClearAckRx);
    let mut bytes = Vec::new();
    recorder
        .finish(6, Outcome::Disconnected)
        .write(&mut bytes)
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("\"rows\":2,\"dropped\":2"));
    rejects(&bytes, InvalidTrace::DroppedRecords);
}

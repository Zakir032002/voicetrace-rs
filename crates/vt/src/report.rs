//! Offline HTML presentation of verified replay evidence.

use std::fmt::Write;

use vt_audit::Verdict;
use vt_lab::{
    Run,
    shrink::{Experiment, Finding, Order},
};

const STYLE: &str = r#"
:root{color-scheme:light;font:16px/1.5 system-ui,sans-serif;color:#15262b;background:#f4f7f7}
body{margin:0}main{max-width:66rem;margin:auto;padding:clamp(1rem,4vw,3rem)}
h1,h2,h3,p{margin-top:0}h1{line-height:1.12;font-size:clamp(2rem,5vw,3.2rem)}
section{background:white;border:1px solid #cedadc;border-radius:.75rem;padding:clamp(1rem,3vw,1.5rem);margin:1rem 0}
h3{margin-bottom:.4rem}article+article{border-top:1px solid #cedadc;margin-top:1rem;padding-top:1rem}
dl{display:grid;grid-template-columns:repeat(auto-fit,minmax(11rem,1fr));gap:.6rem;margin:.6rem 0}
dt{color:#40565a;font-size:.9rem}dd{margin:0;font-weight:600}code{font-size:.92em;overflow-wrap:anywhere}
.axis{display:flex;justify-content:space-between;font: .82rem ui-monospace,monospace;color:#40565a}
.track{position:relative;height:6.25rem;border-inline:1px solid #9cb0b4;border-radius:.25rem;
background:repeating-linear-gradient(to bottom,#edf3f3 0px,#edf3f3 18px,#c8d7d9 19px,#edf3f3 20px)}
.marker{position:absolute;transform:translateX(-50%);top:calc(var(--lane) * 20px);line-height:1.1;
min-width:1.1rem;text-align:center;border-radius:.2rem;font-weight:700;background:#23556a;color:white}
.marker[data-key=B]{background:#643c77}.marker[data-key=A]{background:#276240}
.pass{color:#236042}.fail{color:#982c26}.inconclusive{color:#78500c}
.evidence{overflow-wrap:anywhere}.legend{margin:.6rem 0;color:#40565a;font-size:.9rem}
"#;

struct Point {
    label: &'static str,
    key: &'static str,
    us: Option<u64>,
    seq: Option<u64>,
}

fn points(run: &Run, order: Order) -> [Point; 5] {
    let t = run.timing;
    [
        Point {
            label: "Clear receipt",
            key: "C",
            us: t.clear_receipt_us,
            seq: None,
        },
        Point {
            label: "Ready",
            key: "R",
            us: t.ready_us,
            seq: None,
        },
        Point {
            label: "First B write",
            key: "B",
            us: t.first_b_written_us,
            seq: order.first_b_seq,
        },
        Point {
            label: "Qualifying acknowledgement",
            key: "A",
            us: t.qualifying_ack_us,
            seq: order.qualifying_ack_seq,
        },
        Point {
            label: "Timeout",
            key: "T",
            us: t.timeout_us,
            seq: None,
        },
    ]
}

pub(super) fn render(finding: &Finding) -> String {
    let mut out = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>Synthetic replay reduction</title><style>{STYLE}</style><body><main>\
         <header><h1>Synthetic replay reduction</h1>\
         <p>Timings are relative to the interrupt. Eager and gated runs use the same scenario.</p></header>"
    );
    let stats = &finding.stats;
    out.push_str("<section><h2>Reduction</h2><dl>");
    detail(
        &mut out,
        "Removable inputs",
        &format!(
            "{} → {}",
            stats.original_input_count, stats.reduced_input_count
        ),
    );
    detail(&mut out, "Removed fields", &field_list(&stats.removed));
    detail(&mut out, "Retained fields", &field_list(&stats.retained));
    detail(&mut out, "Termination", stats.termination.label());
    detail(&mut out, "Minimality", stats.minimality);
    detail(
        &mut out,
        "Candidate evaluations",
        &format!("{} of {}", stats.attempts, stats.budget),
    );
    detail(&mut out, "Cache hits", &stats.cache_hits.to_string());
    detail(&mut out, "Seed", &finding.seed.to_string());
    out.push_str("</dl></section>");

    let scale = [&finding.original, &finding.reduced]
        .into_iter()
        .flat_map(|e| {
            points(&e.comparison.eager, e.eager_order)
                .into_iter()
                .chain(points(&e.comparison.gated, e.gated_order))
        })
        .filter_map(|point| point.us)
        .max()
        .unwrap_or(1)
        .max(1);
    out.push_str("<section><h2>Timelines</h2><p class=\"legend\">Shared scale in µs. C clear receipt · R ready · B first write · A qualifying acknowledgement · T timeout</p>");
    timelines(&mut out, "Original scenario", &finding.original, scale);
    timelines(&mut out, "Reduced scenario", &finding.reduced, scale);
    write!(out, "</section><section><h2>Reproduce the reduced case</h2><p><code>{}</code></p></section></main></body></html>",
        escape(&finding.reproduction)).unwrap();
    out
}

fn timelines(out: &mut String, label: &str, experiment: &Experiment, scale: u64) {
    let c = &experiment.comparison;
    write!(out, "<article><h3>{}</h3><dl>", escape(label)).unwrap();
    detail(out, "Added gate wait", &time(c.added_wait_us));
    detail(out, "Scenario SHA-256", &c.scenario_sha256);
    out.push_str("</dl>");
    for (run, order) in [
        (&c.eager, experiment.eager_order),
        (&c.gated, experiment.gated_order),
    ] {
        let (verdict, class) = match run.audit.verdict {
            Verdict::Pass => ("PASS", "pass"),
            Verdict::Fail => ("FAIL", "fail"),
            Verdict::Inconclusive => ("INCONCLUSIVE", "inconclusive"),
        };
        write!(out, "<h4>{} · <span class=\"{class}\">{verdict}</span> {}</h4>\
            <div class=\"axis\" aria-hidden=\"true\"><span>0</span><span>{}</span><span>{scale}</span></div>\
            <div class=\"track\" aria-hidden=\"true\">",
            escape(run.producer), escape(run.audit.code), scale / 2).unwrap();
        let timeline = points(run, order);
        for (lane, point) in timeline.iter().enumerate() {
            if let Some(us) = point.us {
                let position = u128::from(us) * 10_000 / u128::from(scale);
                write!(out, "<span class=\"marker\" data-key=\"{}\" style=\"left:{}.{:02}%;--lane:{lane}\">{}</span>",
                    point.key, position / 100, position % 100, point.key).unwrap();
            }
        }
        out.push_str("</div><dl>");
        for point in timeline {
            let mut value = time(point.us);
            if let Some(seq) = point.seq {
                write!(value, " · event #{seq}").unwrap();
            }
            detail(out, point.label, &value);
        }
        if let Some(outcome) = run.audit.session_outcome {
            detail(out, "Session outcome", &format!("{outcome:?}"));
        }
        detail(out, "Ordering exposure", &time(run.audit.early_by_us));
        detail(out, "Trace SHA-256", &run.trace_sha256);
        out.push_str("</dl>");
    }
    out.push_str("</article>");
}

fn detail(out: &mut String, label: &str, value: &str) {
    write!(
        out,
        "<div class=\"evidence\"><dt>{}</dt><dd>{}</dd></div>",
        escape(label),
        escape(value)
    )
    .unwrap();
}

fn field_list(fields: &[&str]) -> String {
    if fields.is_empty() {
        "None".into()
    } else {
        fields.join(", ")
    }
}

fn time(us: Option<u64>) -> String {
    us.map_or_else(|| "Absent".into(), |us| format!("{us} µs"))
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use vt_lab::shrink::{Stats, Termination};
    use vt_trace::Source;

    #[test]
    fn renders_clean_and_inconclusive_evidence_and_escapes_dynamic_text() {
        let fast = include_str!("../../../fixtures/fast.toml");
        let clean =
            Experiment::from_comparison(vt_lab::replay(fast.as_bytes(), 42).unwrap()).unwrap();
        let close = format!("{fast}\nclose_after_interrupt_us = 1\nclear_write_delay_us = 2\n");
        let inconclusive =
            Experiment::from_comparison(vt_lab::replay(close.as_bytes(), 42).unwrap()).unwrap();
        let finding = Finding {
            version: 1,
            source: Source::Synthetic,
            seed: 42,
            stats: Stats {
                budget: 0,
                attempts: 0,
                cache_hits: 0,
                original_input_count: 0,
                reduced_input_count: 0,
                removed: vec![],
                retained: vec![],
                termination: Termination::OneMinimal,
                minimality: "one-minimal",
            },
            original: clean,
            reduced: inconclusive,
            reproduction: "<script> ' \" &".to_string(),
        };
        let html = render(&finding);
        assert!(html.contains("PASS</span> normal_release"));
        assert!(html.contains("INCONCLUSIVE</span> incomplete_session"));
        assert!(!html.contains("FAIL</span>"));
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt; &#39; &quot; &amp;"));
    }
}

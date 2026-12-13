# VoiceTrace-RS

- Read the relevant interfaces and tests first. Expand scope only when needed. Keep changes focused and preserve unrelated edits.
- Use targeted Cargo tests while iterating. Reuse the build cache. Inspect concise failure excerpts and retain exit codes.
- Verify the final diff with formatting, strict Clippy, workspace tests and existing CI. Reuse passing results for identical checks on the same revision and environment. Rerun affected checks after changes. Never weaken checks or report unverified success.
- Keep vt-core deterministic and vt-audit independent of client and lab logic. Preserve trace compatibility, bounded processing and privacy. Label synthetic and loopback evidence accurately.
- Report the result, evidence, remaining risks and links briefly. Avoid repeating the diff.

"""Reproduce a controlled PCM16 -> mu-law comparison for one pinned Python example.

Run with CPython 3.12 and FFmpeg. Extracts only the two pinned conversion functions.
No telephone traffic, credentials, recorded speech, provider SDK or Rust binary needed.
"""
import argparse
import ast
import hashlib
import json
from pathlib import Path
import platform
import struct
import subprocess
import sys
import warnings

PIN = "c91f8488acd411d54f2e27d13f5cba603c163a44"
SHA = "61451af2800815d35e9c61598dd1b25d0045fad36d37ea521551968b59ec60a4"
N = 65536


def conversion_functions(path):
    src = path.read_bytes()
    if hashlib.sha256(src).hexdigest() != SHA:
        raise ValueError("unexpected agent.py SHA-256, use pinned bytes")
    tree = ast.parse(src)
    names = {"_linear_to_mulaw", "pcm16_to_mulaw"}
    tree.body = [fn for fn in tree.body if isinstance(fn, ast.FunctionDef) and fn.name in names]
    if len(tree.body) != 2:
        raise ValueError("unexpected converter layout")
    local = {"struct": struct}
    exec(compile(tree, "pinned-conversion-only", "exec"), local)
    return local["pcm16_to_mulaw"]


def candidate(sample):
    # Explicit CPython-compatible arithmetic: shift before taking magnitude.
    q = sample >> 2
    biased = min(abs(q) + 33, 8191)
    exponent = biased.bit_length() - 6
    mantissa = (biased >> (exponent + 1)) & 15
    return (0x7F if q < 0 else 0xFF) ^ ((exponent << 4) | mantissa)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agent", type=Path, required=True)
    parser.add_argument("--rust-table", type=Path,
                        help="optional 65536 raw encoded bytes in ascending signed input order")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    args = parser.parse_args()
    source = conversion_functions(args.agent)
    if sys.version_info[:2] != (3, 12) or sys.byteorder != "little":
        raise ValueError("this comparison uses little-endian Python 3.12")
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        import audioop

    all_samples = range(-32768, 32768)
    pcm = struct.pack("<65536h", *all_samples)
    upstream = source(pcm)
    standard_lib = audioop.lin2ulaw(pcm, 2)
    version = subprocess.check_output([args.ffmpeg, "-version"], timeout=10).decode().splitlines()[0]
    other = subprocess.run(
        [args.ffmpeg, "-nostdin", "-loglevel", "error", "-f", "s16le", "-ar", "8000",
         "-ac", "1", "-i", "pipe:0", "-c:a", "pcm_mulaw", "-f", "mulaw", "pipe:1"],
        input=pcm, capture_output=True, check=True, timeout=15).stdout
    proposed = bytes(map(candidate, all_samples))
    tables = {"example": upstream, "audioop": standard_lib, "ffmpeg": other,
              "candidate": proposed}
    if args.rust_table:
        if args.rust_table.stat().st_size != N:
            raise ValueError("wrong Rust table size")
        tables["rust"] = args.rust_table.read_bytes()
    if any(len(t) != N for t in tables.values()):
        raise ValueError("incorrect table length")
    agreed = [i for i in range(N) if standard_lib[i] == other[i]]

    def inspect(enc):
        return dict(sha256=digest(enc), unique_codes=len(set(enc)),
                    mismatches_on_agreed_inputs=sum(enc[i] != standard_lib[i] for i in agreed),
                    mismatches_vs_audioop=sum(a != b for a, b in zip(enc, standard_lib)))

    out = dict(source_commit=PIN, source_sha256=SHA, python=platform.python_version(),
               ffmpeg=version, input="ascending signed 16-bit LE PCM, single channel",
               count=N, references_agree=len(agreed), references_disagree=N-len(agreed),
               tables={name: inspect(data) for name, data in tables.items()},
               examples=[dict(pcm=s, **{k: f"0x{v[s+32768]:02X}" for k, v in tables.items()})
                         for s in (-32768, -512, 0, 512, 4096, 16384, 32767)])
    print(json.dumps(out, indent=2, sort_keys=True))
    # The example is the subject of measurement. The check's pass condition is
    # parity of our own explicitly named profile with audioop, including boundaries.
    return int(proposed != standard_lib or ("rust" in tables and tables["rust"] != standard_lib))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        sys.exit(f"reference comparison unavailable: {exc}")

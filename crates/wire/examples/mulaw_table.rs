use std::io::{self, BufWriter, Write};

use vt_wire::encode_mulaw_audioop_312;

fn main() -> io::Result<()> {
    let mut output = BufWriter::new(io::stdout().lock());
    for sample in i16::MIN..=i16::MAX {
        output.write_all(&[encode_mulaw_audioop_312(sample)])?;
    }
    output.flush()
}

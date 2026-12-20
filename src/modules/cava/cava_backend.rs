// cava/cava_backend — audio spectrum reader via cava's raw output.

use std::io::BufRead;

pub struct CavaBackend {
    pub bars: usize,
    pub values: Vec<u8>,
}

impl CavaBackend {
    pub fn new(bars: usize) -> Self {
        Self {
            bars,
            values: vec![0; bars],
        }
    }

    pub fn read<R: BufRead>(&mut self, reader: &mut R) -> std::io::Result<()> {
        let mut line = String::new();
        while reader.read_line(&mut line)? > 0 {
            let values: Vec<u8> = line
                .split_whitespace()
                .filter_map(|part| part.parse::<u8>().ok())
                .collect();
            if values.len() == self.bars {
                self.values = values;
                return Ok(());
            }
            line.clear();
        }
        Ok(())
    }
}

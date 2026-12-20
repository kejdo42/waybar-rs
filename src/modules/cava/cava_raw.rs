// cava/cava_raw — raw byte output parser.

pub fn parse(line: &str, bars: usize) -> Vec<u8> {
    line.split_whitespace()
        .filter_map(|value| value.parse::<u8>().ok())
        .take(bars)
        .collect()
}

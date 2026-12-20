// regex_input.hpp — upstream guards libstdc++'s backtracking regex with a step
// limit. Rust's `regex` crate is linear-time by construction, so no counter is
// needed; the type is kept for structural parity.

pub const MAX_STEPS: usize = 250_000;

pub struct RegexInput<'a> {
    pub text: &'a str,
}

impl<'a> RegexInput<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { text }
    }
}

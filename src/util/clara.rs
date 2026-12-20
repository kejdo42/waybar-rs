// clara.hpp — command-line parsing.
//
// The C++ project vendors Clara v1.1.5 (header-only). The Rust port maps it
// onto `clap`; this module re-exports the `clap` surface and adds the
// `clara::detail` namespacing plus `Args`, matching the upstream shape.

pub use clap::{Arg, ArgAction, Command, Parser};

pub const CLARA_CONFIG_CONSOLE_WIDTH: usize = 80;

pub mod detail {
    pub use super::*;

    /// `clara::detail::Args(argc, argv)`. We take an iterator of owned
    /// strings; `from_env()` mirrors `Args(argc, argv)` on `std::env::args`.
    pub struct Args {
        pub argv: Vec<String>,
    }

    impl Args {
        pub fn new<I, S>(argv: I) -> Self
        where
            I: IntoIterator<Item = S>,
            S: Into<String>,
        {
            Self {
                argv: argv.into_iter().map(Into::into).collect(),
            }
        }

        /// `Args(argc, argv)` over a C-style argv; `argv[0]` is the program
        /// name, `argc` bounds the read. Non-UTF-8 arguments are converted
        /// lossily, matching `clara` reading raw bytes.
        ///
        /// # Safety
        /// `argv` must point at `argc` valid NUL-terminated C strings.
        pub unsafe fn from_c(argc: i32, argv: *const *const std::os::raw::c_char) -> Self {
            let mut args = Vec::new();
            if !argv.is_null() {
                let n = if argc < 0 { 0 } else { argc as usize };
                for i in 0..n {
                    // SAFETY: caller guarantees `argc` valid NUL-terminated
                    // strings at `argv[0..argc]`; `wrapping_add` keeps the
                    // pointer arithmetic in-bounds for `i < n`.
                    let ptr = unsafe { argv.wrapping_add(i).read() };
                    if ptr.is_null() {
                        break;
                    }
                    // SAFETY: `ptr` is a valid NUL-terminated C string.
                    let c_str = unsafe { std::ffi::CStr::from_ptr(ptr) };
                    args.push(c_str.to_string_lossy().into_owned());
                }
            }
            Self { argv: args }
        }

        pub fn from_env() -> Self {
            Self::new(std::env::args())
        }
    }

    /// `clara::detail::Opt`. We expose clap's `Arg`; construct flag/value
    /// arguments with [`Opt::flag`] / [`Opt::value`].
    pub type Opt = Arg;

    /// `clara::detail::Help`. Clap supplies `-h/--help` automatically; this
    /// convenience returns an `ArgAction::Help` argument matching clara's
    /// `Help(show_help)`, where `show_help` would receive the flag.
    pub fn help(_show_help: &mut bool) -> Arg {
        Arg::new("help")
            .short('h')
            .long("help")
            .action(ArgAction::Help)
            .help("Show help")
    }
}

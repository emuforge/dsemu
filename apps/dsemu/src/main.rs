//! dsemu's standalone mode on the desktop: all of it is in `lib.rs`.
#![forbid(unsafe_code)]

#[cfg(not(target_os = "android"))]
fn main() -> std::process::ExitCode {
    dsemu::main()
}

#[cfg(target_os = "android")]
fn main() {}

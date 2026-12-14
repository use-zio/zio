//! Throwaway probe for the ADR-088 effect slice: evaluates a source
//! snippet on the bytecode VM face and prints the value or the error.
//!
//! Usage: `cargo run -p zio-core --example eff_probe -- <file.zio>`
//!        (or pipe source on stdin).

use zio_core::{CapabilitySet, Session, SessionDefaults};

fn main() {
    let mut source = String::new();
    match std::env::args().nth(1) {
        Some(path) => source = std::fs::read_to_string(&path).expect("read"),
        None => {
            use std::io::Read;
            std::io::stdin().read_to_string(&mut source).expect("stdin");
        }
    }
    let session = Session::new(CapabilitySet::empty(), SessionDefaults::default());
    let result = session.eval("probe", &source);
    match result.error {
        Some(error) => println!("ERROR: {error}"),
        None => println!("VALUE: {:?}", result.value.expect("value")),
    }
}

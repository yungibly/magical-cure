//! cure: clears up what coding agents leave behind. Start with DESIGN.md.

// Until the parts are joined up.
#![allow(dead_code)]

mod act;
mod cli;
mod demo;
mod engine;
mod model;
mod scan;
mod triage;
mod tui;

fn main() {
    let args = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned());
    std::process::exit(cli::main(args.collect()));
}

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
    let options = tui::Options { policy: model::Policy::default(), calm: std::env::args().any(|a| a == "--calm") };
    if let Err(e) = tui::run(Box::new(demo::Demo::from_env()), options) {
        eprintln!("cure: {e}");
        std::process::exit(1);
    }
}

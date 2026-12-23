//! Stopping processes.

use crate::model::Stop;
use std::time::Duration;

/// Ask every member to end (SIGTERM), wait up to `patience`, then insist
/// (SIGKILL). Checks pid and start time before every signal. Ok if none is left.
pub fn stop(what: &Stop, patience: Duration) -> Result<(), String> {
    let _ = (what, patience);
    todo!("procs")
}

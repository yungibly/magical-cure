//! What is running, folded into units a person would recognise. Linux only.

use crate::model::{Machine, ProcId, Unit};

/// Keeps what is needed between samples: cpu times, last activity.
#[derive(Default)]
pub struct Sampler {}

impl Sampler {
    pub fn new() -> Self {
        Sampler::default()
    }

    /// Look at all processes of this user. Leaves out cure itself and the
    /// programs it was started from, except that an agent or editor among them is kept.
    pub fn sample(&mut self) -> (Vec<Unit>, Machine) {
        todo!("procs")
    }
}

/// Still the same process as when it was sampled?
pub fn is_alive(id: ProcId) -> bool {
    let _ = id;
    todo!("procs")
}

/// Look again, right before acting: the name of an agent or editor that is at
/// work in this folder or below it, leaving out the units in `known`.
pub fn somebody_in(path: &std::path::Path, known: &[ProcId]) -> Option<String> {
    let _ = (path, known);
    todo!("procs")
}

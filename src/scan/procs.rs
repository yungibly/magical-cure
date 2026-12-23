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

/// Who is in a folder right now, or below it: the [`Unit::label`] of an agent,
/// an editor or a shell, in this order.
pub fn somebody_in(folder: &std::path::Path) -> Option<String> {
    let _ = folder;
    todo!("procs")
}

//! World -> rows. Pure: all judgement lives here, and all of it can be tested.

use crate::model::{Item, Policy, World};

/// The rows, in display order.
pub fn items(world: &World, policy: &Policy) -> Vec<Item> {
    let _ = (world, policy);
    todo!("triage")
}

/// The line next to the heart.
pub fn sentence(world: &World, items: &[Item]) -> String {
    let _ = (world, items);
    todo!("triage")
}

/// 0.0 = a lot was left behind, 1.0 = nothing can go. Fills the heart.
pub fn wellness(items: &[Item]) -> f32 {
    let _ = items;
    todo!("triage")
}

/// `460 MB`, `1.2 GB`, `38 KB`
pub fn bytes(n: u64) -> String {
    let _ = n;
    todo!("triage")
}

/// `now`, `12m`, `3h`, `8d`, `5w`
pub fn ago(seconds: i64) -> String {
    let _ = seconds;
    todo!("triage")
}

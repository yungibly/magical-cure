//! Items -> Plan. Decides everything; `run` only carries it out.

use crate::model::{Item, Plan, World};

#[derive(Clone, Copy, Debug)]
pub struct Choices {
    /// Delete the branch together with its worktree.
    pub branches: bool,
}

impl Default for Choices {
    fn default() -> Self {
        Choices { branches: true }
    }
}

/// The plan for clearing `items`. Main checkouts are never removed: asked to
/// clear one, the plan stops what runs in it and deletes its build folders.
pub fn clear(world: &World, items: &[&Item], choices: Choices) -> Plan {
    let _ = (world, items, choices);
    todo!("act")
}

/// The plan for deleting the build folders of a checkout.
pub fn trim(world: &World, checkout: &std::path::Path) -> Plan {
    let _ = (world, checkout);
    todo!("act")
}

#[path = "custom_mod.rs"]
pub mod custom;

pub struct WorkspaceSummary {
    pub crate_name: &'static str,
}

impl WorkspaceSummary {
    pub fn new() -> Self {
        Self {
            crate_name: custom::fixture_label(),
        }
    }
}

impl Default for WorkspaceSummary {
    fn default() -> Self {
        Self::new()
    }
}

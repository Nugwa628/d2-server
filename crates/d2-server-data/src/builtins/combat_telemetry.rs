//! Off-by-default `combat-telemetry` builtin: report states and resistances of units.

use std::sync::Arc;

use d2_mod::ModPlugin;

use super::{BuiltinConfigStore, StubPlugin};

pub const COMBAT_TELEMETRY_NAME: &str = "combat-telemetry";

/// Replace the body with the real plugin once the feature lands; the registration stays as is.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(StubPlugin::new(COMBAT_TELEMETRY_NAME, "Combat Telemetry", store))
}

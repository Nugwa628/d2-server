//! Off-by-default `belt-refill` builtin: refill belt potions from the backpack.

use std::sync::Arc;

use d2_mod::ModPlugin;

use super::{BuiltinConfigStore, StubPlugin};

pub const BELT_REFILL_NAME: &str = "belt-refill";

/// Replace the body with the real plugin once the feature lands; the registration stays as is.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(StubPlugin::new(BELT_REFILL_NAME, "Belt Refill", store))
}

//! Off-by-default `vendor-refresh` builtin: reroll vendor stock on request.

use std::sync::Arc;

use d2_mod::ModPlugin;

use super::{BuiltinConfigStore, StubPlugin};

pub const VENDOR_REFRESH_NAME: &str = "vendor-refresh";

/// Replace the body with the real plugin once the feature lands; the registration stays as is.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(StubPlugin::new(VENDOR_REFRESH_NAME, "Vendor Refresh", store))
}

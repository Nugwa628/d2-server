//! Off-by-default `stash-tabs` builtin: extra shared stash tabs.

use std::sync::Arc;

use d2_mod::ModPlugin;

use super::{BuiltinConfigStore, StubPlugin};

pub const STASH_TABS_NAME: &str = "stash-tabs";

/// Replace the body with the real plugin once the feature lands; the registration stays as is.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(StubPlugin::new(STASH_TABS_NAME, "Stash Tabs", store))
}

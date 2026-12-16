//! Off-by-default `stash-send` builtin: send items between stash tabs and the backpack.

use std::sync::Arc;

use d2_mod::ModPlugin;

use super::{BuiltinConfigStore, StubPlugin};

pub const STASH_SEND_NAME: &str = "stash-send";

/// Replace the body with the real plugin once the feature lands; the registration stays as is.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(StubPlugin::new(STASH_SEND_NAME, "Stash Send", store))
}

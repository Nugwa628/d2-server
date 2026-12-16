//! Off-by-default `dev-menu` builtin: player-owned session developer tools.

use std::sync::Arc;

use d2_mod::ModPlugin;

use super::{BuiltinConfigStore, StubPlugin};

pub const DEV_MENU_NAME: &str = "dev-menu";

/// Replace the body with the real plugin once the feature lands; the registration stays as is.
pub(super) fn create(store: Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin> {
    Box::new(StubPlugin::new(DEV_MENU_NAME, "Dev Menu", store))
}

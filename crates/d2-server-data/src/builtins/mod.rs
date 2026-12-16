//! Opt-in server builtins that need the typed `ModWorldBridge` economy, storage and telemetry calls.
//!
//! Every builtin is registered by name in [`register_all`], which only makes it available: a mod
//! package activates one with `builtin_plugin = "<name>"` and then sets `enabled = true` in its
//! `[config.<name>]` table. Without both, nothing runs and no hook is registered.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use d2_mod::{
    BuiltinPluginRegistry, LogLevel, ModConfig, ModContext, ModPlugin, ModResult, PluginMetadata,
};

pub mod belt_refill;
pub mod combat_telemetry;
pub mod dev_menu;
pub mod player_pages;
pub mod stash_send;
pub mod stash_tabs;
pub mod vendor_refresh;

/// Registered builtin names in registration order.
pub const BUILTIN_NAMES: [&str; 7] = [
    player_pages::PLAYER_PAGES_NAME,
    stash_tabs::STASH_TABS_NAME,
    stash_send::STASH_SEND_NAME,
    belt_refill::BELT_REFILL_NAME,
    vendor_refresh::VENDOR_REFRESH_NAME,
    combat_telemetry::COMBAT_TELEMETRY_NAME,
    dev_menu::DEV_MENU_NAME,
];

/// The `[config]` tables of the loaded mod packages, keyed by mod id.
#[derive(Default)]
pub struct BuiltinConfigStore {
    by_mod: RwLock<BTreeMap<String, ModConfig>>,
}

impl BuiltinConfigStore {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    pub fn set(&self, mod_id: &str, config: ModConfig) {
        self.by_mod
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(mod_id.to_owned(), config);
    }

    /// Whether `mod_id` set `enabled = true` in its `[config.<builtin>]` table.
    pub fn is_enabled(&self, mod_id: &str, builtin: &str) -> bool {
        self.by_mod
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(mod_id)
            .and_then(|config| config.get_bool(&format!("{builtin}.enabled")))
            .unwrap_or(false)
    }
}

/// Placeholder plugin of a builtin whose feature has not landed: registers no hooks.
pub(crate) struct StubPlugin {
    name: &'static str,
    title: &'static str,
    store: Arc<BuiltinConfigStore>,
}

impl StubPlugin {
    pub(crate) fn new(name: &'static str, title: &'static str, store: Arc<BuiltinConfigStore>) -> Self {
        Self { name, title, store }
    }
}

impl ModPlugin for StubPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(self.name, self.title, "0.0.0");
        meta.required = false;
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        if self.store.is_enabled(ctx.plugin_id().as_str(), self.name) {
            ctx.logger().log(
                ctx.plugin_id().as_str(),
                LogLevel::Warn,
                &format!("builtin '{}' is enabled but not implemented yet", self.name),
            );
        }
        Ok(())
    }
}

/// Makes every builtin available to `builtin_plugin` lookups; instantiated only when a mod names it.
pub fn register_all(registry: &mut BuiltinPluginRegistry, store: &Arc<BuiltinConfigStore>) {
    type Factory = fn(Arc<BuiltinConfigStore>) -> Box<dyn ModPlugin>;
    let builtins: [(&str, Factory); 7] = [
        (player_pages::PLAYER_PAGES_NAME, player_pages::create),
        (stash_tabs::STASH_TABS_NAME, stash_tabs::create),
        (stash_send::STASH_SEND_NAME, stash_send::create),
        (belt_refill::BELT_REFILL_NAME, belt_refill::create),
        (vendor_refresh::VENDOR_REFRESH_NAME, vendor_refresh::create),
        (combat_telemetry::COMBAT_TELEMETRY_NAME, combat_telemetry::create),
        (dev_menu::DEV_MENU_NAME, dev_menu::create),
    ];
    for (name, create) in builtins {
        let store = Arc::clone(store);
        registry.register(name, move || create(Arc::clone(&store)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::{HookRegistry, ModManager, ModManifest};

    fn manager(store: &Arc<BuiltinConfigStore>) -> ModManager {
        let mut manager = ModManager::new(Arc::new(HookRegistry::new()));
        manager.set_server_mode(true);
        register_all(manager.builtins_mut(), store);
        manager
    }

    #[test]
    fn every_builtin_is_registered_but_nothing_is_active_by_default() {
        let store = BuiltinConfigStore::new();
        let mut manager = manager(&store);
        for name in BUILTIN_NAMES {
            assert!(manager.builtins_mut().contains(name), "{name} not registered");
        }
        assert!(manager.enable_all().unwrap().is_empty());
    }

    #[test]
    fn a_mod_activates_a_builtin_stub_only_when_it_names_it() {
        let toml = format!(
            "id = 'pages'\nname = 'Pages'\nbuiltin_plugin = '{}'\n[config.player-pages]\nenabled = true",
            player_pages::PLAYER_PAGES_NAME
        );
        let manifest = ModManifest::parse_toml(&toml).unwrap();
        let store = BuiltinConfigStore::new();
        store.set("pages", manifest.config.clone());
        let mut manager = manager(&store);
        manager.register_manifest(manifest, None).unwrap();
        assert_eq!(manager.enable_all().unwrap().len(), 1);
        assert!(store.is_enabled("pages", "player-pages"));
        assert!(!store.is_enabled("pages", "stash-tabs"));
        assert!(!store.is_enabled("other", "player-pages"));
    }
}

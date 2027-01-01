use plugin_toolkit::anyhow::{anyhow, Result};
use plugin_toolkit::contract::config::OrcaEnv;
use plugin_toolkit::instances::{instances, InstanceConfig, PluginInstance};
use plugin_toolkit::secrets::get_required;
use plugin_toolkit::tool_manifest::minimal_ctx;

use crate::api::Ll;

#[derive(
    Debug, Clone, plugin_toolkit::serde::Deserialize, plugin_toolkit::schemars::JsonSchema,
)]
#[serde(crate = "plugin_toolkit::serde")]
#[schemars(crate = "plugin_toolkit::schemars")]
pub struct LazylibrarianInstance {
    pub base_url: String,
}

impl InstanceConfig for LazylibrarianInstance {
    const PLUGIN: &'static str = "lazylibrarian";
}

fn enabled() -> Result<Vec<PluginInstance<LazylibrarianInstance>>> {
    let mut ctx = minimal_ctx(OrcaEnv::default());
    ctx.set_plugin_principal(LazylibrarianInstance::PLUGIN);
    let mut all: Vec<_> = instances::<LazylibrarianInstance>(&ctx)?
        .into_iter()
        .filter(|i| i.enabled)
        .collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

pub fn connect_to(instance: &PluginInstance<LazylibrarianInstance>) -> Result<Ll> {
    let decl = instance.secrets.get("api_key").ok_or_else(|| {
        anyhow!(
            "lazylibrarian instance `{}` has no `api_key` secret",
            instance.name
        )
    })?;
    let api_key = get_required(&decl.path.to_string())?;
    Ok(Ll::new(&instance.config.base_url, api_key.expose_secret()))
}

pub fn connect(name: Option<&str>) -> Result<Option<Ll>> {
    enabled()?
        .iter()
        .find(|i| name.is_none_or(|n| i.name == n))
        .map(connect_to)
        .transpose()
}

use plugin_toolkit::prelude::*;

use crate::api::{Author, Ll};
use crate::endpoint_db;

pub async fn connect(name: &str) -> Result<Ll> {
    let api_key = plugin_toolkit::secrets::resolve_scoped("lazylibrarian", name, "api_key")?;
    let row = endpoint_db::require(name)?;
    require_routes(name, &row.routes)?;
    let base_url = route::resolve_reachable(name, &row.routes, false).await?;
    Ok(Ll::new(&base_url, api_key.expose_secret()))
}

pub fn require_routes<T>(name: &str, routes: &[T]) -> Result<()> {
    if routes.is_empty() {
        bail!("endpoint {name} has no routes; set routes (base_url is no longer used)");
    }
    Ok(())
}

#[orca_struct(args)]
pub struct EndpointArgs {
    #[orca(description = "Registered lazylibrarian endpoint name.")]
    #[arg(long)]
    pub name: String,
}

#[orca_tool(
    id = "01a267ea-2463-7128-aa08-01e756db9a9b",
    domain = "lazylibrarian",
    verb = "authors.list",
    role = "read",
    description = "List tracked authors with status and have/total book counts (`getIndex`)."
)]
async fn lazylibrarian_authors_list(args: EndpointArgs, _ctx: &ToolCtx) -> Result<Vec<Author>> {
    connect(&args.name).await?.authors().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_routes_give_a_clear_error() {
        let e = require_routes::<String>("ll", &[]).unwrap_err().to_string();
        assert_eq!(
            e,
            "endpoint ll has no routes; set routes (base_url is no longer used)"
        );
        assert!(require_routes("ll", &["http://ll.test".to_string()]).is_ok());
    }

    #[test]
    fn seam_covered_verbs_are_not_bespoke_tools() {
        let names: Vec<&str> = plugin_toolkit::tool_registry::registered_tools()
            .iter()
            .map(|t| t.name())
            .collect();
        assert!(names.contains(&"lazylibrarian.authors.list"));
        for gone in [
            "books.list",
            "books.want",
            "books.skip",
            "wanted.search",
            "downloads.process",
            "library.scan",
            "parity.list",
        ] {
            assert!(
                !names.contains(&format!("lazylibrarian.{gone}").as_str()),
                "{gone}"
            );
        }
    }
}

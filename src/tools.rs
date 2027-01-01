use plugin_toolkit::prelude::*;

use crate::api::Author;
use crate::instance;

#[orca::object(args)]
pub struct InstanceArgs {
    #[arg(long)]
    pub name: String,
}

#[orca::tool(
    id = "01a267ea-2463-7128-aa08-01e756db9a9b",
    domain = "lazylibrarian",
    verb = "authors.list",
    role = "read",
    description = "List tracked authors with status and have/total book counts."
)]
async fn lazylibrarian_authors_list(args: InstanceArgs, _ctx: &ToolCtx) -> Result<Vec<Author>> {
    instance::connect(Some(&args.name))?
        .ok_or_else(|| anyhow!("no enabled lazylibrarian instance `{}`", args.name))?
        .authors()
        .await
}

pub fn link_anchor() {}

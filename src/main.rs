plugin_toolkit::instrument::bootstrap!();

use plugin_toolkit::media::MediaType;
use plugin_toolkit::plugin::PluginServer;

fn main() -> plugin_toolkit::anyhow::Result<()> {
    lazylibrarian::tools::link_anchor();
    PluginServer::named("lazylibrarian", plugin_toolkit::plugin_version!())
        .tools(["lazylibrarian."])
        .service(lazylibrarian::LazylibrarianBackend::new("lazylibrarian"))
        .media(lazylibrarian::LlMedia::acquires(MediaType::Ebooks))
        .media(lazylibrarian::LlMedia::acquires(MediaType::Audiobooks))
        .instance_config::<lazylibrarian::instance::LazylibrarianInstance>()
        .serve()
}

#![allow(clippy::disallowed_types)]

use plugin_toolkit::service::{
    BoxFuture, Routes, Runtime, ServiceBackend, ServiceCapability, ServiceError, ServiceStatus,
    WorkloadSpec,
};

#[derive(Debug, Clone)]
pub struct LazylibrarianBackend {
    provider: &'static str,
}

impl LazylibrarianBackend {
    pub fn new(provider: &'static str) -> Self {
        Self { provider }
    }
}

impl ServiceBackend for LazylibrarianBackend {
    fn provider(&self) -> &str {
        self.provider
    }

    fn runtimes(&self) -> Vec<Runtime> {
        vec![Runtime::Docker, Runtime::Podman, Runtime::Lxc]
    }

    fn capabilities(&self) -> Vec<ServiceCapability> {
        vec![
            ServiceCapability::Deploy,
            ServiceCapability::Backup,
            ServiceCapability::Restore,
            ServiceCapability::Configure,
            ServiceCapability::Status,
        ]
    }

    fn default_port(&self) -> u16 {
        5299
    }

    fn data_paths(&self) -> Vec<String> {
        vec!["/config".to_string()]
    }

    fn workload_spec<'a>(
        &'a self,
        _runtime: Runtime,
        _instance: &'a str,
        _routes: &'a Routes,
    ) -> BoxFuture<'a, Result<WorkloadSpec, ServiceError>> {
        Box::pin(async move { Err(ServiceError::unimplemented("lazylibrarian.workload_spec")) })
    }

    fn configure<'a>(
        &'a self,
        _instance: &'a str,
        _routes: &'a Routes,
        _config: &'a str,
    ) -> BoxFuture<'a, Result<(), ServiceError>> {
        Box::pin(async move { Err(ServiceError::unimplemented("lazylibrarian.configure")) })
    }

    fn status<'a>(
        &'a self,
        _instance: &'a str,
        _routes: &'a Routes,
    ) -> BoxFuture<'a, Result<ServiceStatus, ServiceError>> {
        Box::pin(async move { Err(ServiceError::unimplemented("lazylibrarian.status")) })
    }
}

pub mod api;
pub mod media;
pub mod parity;
pub mod tools;

pub use media::LlMedia;

use plugin_toolkit::clap;

#[plugin_toolkit::endpoint_resource(plugin = "lazylibrarian")]
pub struct LazylibrarianEndpoint {
    pub name: String,
    #[secret]
    pub api_key: String,
    pub enabled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_toolkit::serde_json::{self, json};
    use std::sync::{Arc, Mutex};

    pub(crate) const KEY: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn declares_provider() {
        let b = LazylibrarianBackend::new("lazylibrarian");
        assert_eq!(b.provider(), "lazylibrarian");
    }

    pub(crate) fn serve<F>(
        route: impl Fn(&str) -> Option<(u16, String)> + 'static,
        body: F,
    ) -> Vec<String>
    where
        F: FnOnce(),
    {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        plugin_toolkit::capsink::with_cap_sink(
            Box::new(move |cap: &str, req: &str| {
                assert_eq!(cap, "http.request");
                let req: serde_json::Value = serde_json::from_str(req).unwrap();
                assert_eq!(req["method"], "GET");
                let url = req["url"].as_str().unwrap().to_string();
                let query = url
                    .strip_prefix("http://ll.test/api?")
                    .unwrap_or_else(|| panic!("unexpected url {url}"))
                    .to_string();
                assert!(query.contains(&format!("apikey={KEY}")), "{query}");
                let query = query.replace(&format!("apikey={KEY}&"), "");
                log.lock().unwrap().push(query.clone());
                let (status, body) = route(&query).unwrap_or((404, "Not Found".to_string()));
                Ok(
                    plugin_toolkit::serde_json::to_string(&plugin_toolkit::abi::HttpResponse {
                        status,
                        headers: vec![],
                        body: body.into_bytes(),
                    })
                    .unwrap(),
                )
            }),
            body,
        );
        let out = seen.lock().unwrap().clone();
        out
    }

    pub(crate) fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(f)
    }

    pub(crate) fn ll() -> api::Ll {
        api::Ll::new("http://ll.test/", KEY)
    }

    #[test]
    fn books_read_getallbooks_with_apikey() {
        let mut got = Vec::new();
        let calls = serve(
            |q| {
                (q == "cmd=getAllBooks").then(|| {
                    (
                        200,
                        json!([{"BookID": "GB1", "BookName": "Elantris", "Status": "Open", "audiostatus": "Skipped"}])
                            .to_string(),
                    )
                })
            },
            || got = block(ll().books(&[])).unwrap(),
        );
        assert_eq!(calls, vec!["cmd=getAllBooks"]);
        assert_eq!(got[0].id, "GB1");
        let audio =
            LlMedia::acquires(plugin_toolkit::media::MediaType::Audiobooks).to_item(got[0].clone());
        assert_eq!(audio.status.as_deref(), Some("Skipped"));
    }

    #[test]
    fn getallbooks_requests_64_mib_body_limit() {
        let limits = Arc::new(Mutex::new(Vec::new()));
        let log = limits.clone();
        plugin_toolkit::capsink::with_cap_sink(
            Box::new(move |_cap: &str, req: &str| {
                let req: serde_json::Value = serde_json::from_str(req).unwrap();
                let url = req["url"].as_str().unwrap();
                log.lock().unwrap().push((
                    url.contains("cmd=getAllBooks"),
                    req["max_body_bytes"].clone(),
                ));
                Ok(
                    plugin_toolkit::serde_json::to_string(&plugin_toolkit::abi::HttpResponse {
                        status: 200,
                        headers: vec![],
                        body: b"[]".to_vec(),
                    })
                    .unwrap(),
                )
            }),
            || {
                block(ll().books(&[])).unwrap();
                block(ll().authors()).unwrap();
            },
        );
        assert_eq!(
            *limits.lock().unwrap(),
            vec![
                (true, json!(64 * 1024 * 1024)),
                (false, serde_json::Value::Null)
            ]
        );
    }

    #[test]
    fn bulk_reads_extend_the_request_timeout() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        plugin_toolkit::capsink::with_cap_sink(
            Box::new(move |_cap: &str, req: &str| {
                let req: serde_json::Value = serde_json::from_str(req).unwrap();
                log.lock().unwrap().push(req["timeout_ms"].clone());
                Ok(serde_json::to_string(&plugin_toolkit::abi::HttpResponse {
                    status: 200,
                    headers: vec![],
                    body: b"[]".to_vec(),
                })
                .unwrap())
            }),
            || {
                block(ll().books(&[])).unwrap();
                block(ll().authors()).unwrap();
            },
        );
        assert_eq!(*seen.lock().unwrap(), vec![json!(300_000), json!(null)]);
    }

    #[test]
    fn interrupted_bulk_body_names_the_causes() {
        let mut err = None;
        plugin_toolkit::capsink::with_cap_sink(
            Box::new(|_cap: &str, _req: &str| {
                Err("http.request: request failed: error decoding response body".into())
            }),
            || err = block(ll().books(&[])).err(),
        );
        let msg = err.unwrap().to_string();
        assert!(msg.contains("body read interrupted"), "{msg}");
        assert!(msg.contains("connection reset"), "{msg}");
        assert!(msg.contains("limit"), "{msg}");
        assert!(!msg.contains("MiB"), "{msg}");
    }

    #[test]
    fn non_bulk_decode_errors_are_not_rewritten() {
        let mut err = None;
        plugin_toolkit::capsink::with_cap_sink(
            Box::new(|_cap: &str, _req: &str| {
                Err("http.request: request failed: error decoding response body".into())
            }),
            || err = block(ll().authors()).err(),
        );
        let msg = err.unwrap().to_string();
        assert!(msg.contains("error decoding response body"), "{msg}");
        assert!(!msg.contains("body read interrupted"), "{msg}");
    }

    #[test]
    fn find_book_percent_encodes_the_name() {
        let calls = serve(
            |_| {
                Some((
                    200,
                    json!([{"bookid": "GB9", "bookname": "The Way of Kings"}]).to_string(),
                ))
            },
            || {
                let b = block(ll().find_books("The Way of Kings & more")).unwrap();
                assert_eq!(b[0].id, "GB9");
            },
        );
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("cmd=findBook&name=The"), "{calls:?}");
        assert!(!calls[0].contains(" & "), "{calls:?}");
    }

    #[test]
    fn queue_book_sends_id_and_type() {
        let calls = serve(
            |_| Some((200, "OK".to_string())),
            || block(ll().queue_book("GB1", "AudioBook")).unwrap(),
        );
        assert_eq!(calls, vec!["cmd=queueBook&id=GB1&type=AudioBook"]);
    }

    #[test]
    fn unqueue_book_sends_id_and_type() {
        let calls = serve(
            |_| Some((200, "OK".to_string())),
            || block(ll().unqueue_book("GB1", "eBook")).unwrap(),
        );
        assert_eq!(calls, vec!["cmd=unqueueBook&id=GB1&type=eBook"]);
        serve(
            |_| None,
            || assert!(block(ll().unqueue_book("1&cmd=x", "eBook")).is_err()),
        );
    }

    #[test]
    fn force_process_sends_only_given_options() {
        let calls = serve(
            |_| Some((200, "OK".to_string())),
            || {
                block(ll().force_process(None, false)).unwrap();
                block(ll().force_process(Some("/downloads/books"), true)).unwrap();
            },
        );
        assert_eq!(calls[0], "cmd=forceProcess");
        assert!(
            calls[1].starts_with("cmd=forceProcess&dir=") && calls[1].ends_with("&ignoreclient=1"),
            "{calls:?}"
        );
    }

    #[test]
    fn a_command_fails_unless_upstream_answers_ok() {
        serve(
            |_| Some((200, "Invalid id: GB404".to_string())),
            || {
                let e = block(ll().queue_book("GB404", "eBook")).unwrap_err();
                assert!(e.to_string().contains("Invalid id"), "{e}");
            },
        );
    }

    #[test]
    fn api_refusals_in_a_200_surface_as_errors() {
        serve(
            |_| {
                Some((
                    200,
                    json!({"Success": false, "Data": "", "Error": {"Code": 405, "Message": "Command: queueBook not available with read-only api access key"}})
                        .to_string(),
                ))
            },
            || {
                let e = block(ll().books(&[])).unwrap_err().to_string();
                assert!(e.contains("read-only"), "{e}");
            },
        );
    }

    #[test]
    fn error_bodies_are_truncated_scrubbed_and_keyless() {
        serve(
            |_| {
                Some((
                    500,
                    format!(
                        r#"{{"apikey":"{KEY}","password":"hunter2hunter2","pad":"{}"}}"#,
                        "x".repeat(2000)
                    ),
                ))
            },
            || {
                let e = block(ll().books(&[])).unwrap_err().to_string();
                assert!(e.contains("HTTP 500"), "{e}");
                assert!(e.len() < 400, "{}", e.len());
                assert!(!e.contains(KEY), "{e}");
                assert!(!e.contains("hunter2hunter2"), "{e}");
            },
        );
    }

    #[test]
    fn connect_fails_when_the_api_key_secret_is_missing() {
        let caps = Arc::new(Mutex::new(Vec::new()));
        let log = caps.clone();
        let e = plugin_toolkit::capsink::with_cap_sink(
            Box::new(move |cap: &str, _: &str| {
                log.lock().unwrap().push(cap.to_string());
                match cap {
                    "secret.op" => Ok(serde_json::to_string(&plugin_toolkit::abi::SecretReply {
                        value: None,
                        found: false,
                    })
                    .unwrap()),
                    _ => Err(format!("unexpected {cap}")),
                }
            }),
            || block(tools::connect("ll")).err().unwrap(),
        );
        assert!(format!("{e:#}").contains("lazylibrarian"), "{e:#}");
        assert_eq!(*caps.lock().unwrap(), vec!["secret.op"]);
    }

    #[test]
    fn authors_read_getindex() {
        let calls = serve(
            |_| {
                Some((
                    200,
                    json!([{"AuthorID": "A1", "AuthorName": "N", "HaveBooks": 1}]).to_string(),
                ))
            },
            || assert_eq!(block(ll().authors()).unwrap()[0].id, "A1"),
        );
        assert_eq!(calls, vec!["cmd=getIndex"]);
    }

    #[test]
    fn gateway_502_is_a_typed_upstream_error() {
        let mut err = None;
        serve(
            |_| Some((502, "<html>502 Bad Gateway</html>".to_string())),
            || err = block(ll().books(&[])).err(),
        );
        let err = err.unwrap();
        let typed = err.downcast_ref::<api::UpstreamUnavailable>().unwrap();
        assert_eq!(typed.status, 502);
        assert_eq!(typed.cmd, "getAllBooks");
        assert!(err.to_string().contains("upstream unavailable"), "{err}");
    }

    #[test]
    fn non_gateway_http_errors_stay_plain() {
        let mut err = None;
        serve(
            |_| Some((500, "boom".to_string())),
            || err = block(ll().books(&[])).err(),
        );
        let err = err.unwrap();
        assert!(err.downcast_ref::<api::UpstreamUnavailable>().is_none());
        assert!(err.to_string().contains("HTTP 500"), "{err}");
    }

    #[test]
    fn transport_errors_carrying_the_url_are_redacted() {
        let e = plugin_toolkit::capsink::with_cap_sink(
            Box::new(|_: &str, _: &str| {
                Err(format!(
                    "error sending request for url (http://ll.test/api?apikey={KEY}&cmd=getIndex)"
                ))
            }),
            || block(ll().authors()).unwrap_err().to_string(),
        );
        assert!(e.starts_with("getIndex:"), "{e}");
        assert!(!e.contains(KEY), "{e}");
        assert!(e.contains("apikey=***"), "{e}");
    }
}

#[cfg(test)]
mod row_tolerance_tests {
    use super::tests::{block, ll, serve};
    use plugin_toolkit::serde_json::{self, json};

    #[test]
    fn books_tolerate_odd_rows_and_a_large_list() {
        let mut rows = vec![
            json!({"BookID": "GB1", "BookName": "Ölüm Oyunu", "BookSub": null, "BookDate": "0000",
                   "BookRate": null, "BookDesc": null, "Status": "Open"}),
            json!({"BookID": 4711, "BookName": "吾輩は猫である", "BookRate": "x", "BookDate": 1999,
                   "AuthorName": "Нейтан", "BookDesc": {"a": [1]}, "Status": null}),
            json!(null),
            json!("stray"),
            json!([1, 2]),
        ];
        rows.extend((0..8000).map(|i| {
            json!({"BookID": format!("B{i}"), "BookName": format!("Книга {i}"), "Status": "Skipped"})
        }));
        let body = serde_json::Value::Array(rows).to_string();
        let mut got = Vec::new();
        serve(
            move |_| Some((200, body.clone())),
            || got = block(ll().books(&[])).unwrap(),
        );
        assert_eq!(got.len(), 8005);
        assert_eq!(got[0].title, "Ölüm Oyunu");
        assert_eq!(got[0].subtitle, None);
        assert_eq!(got[0].published.as_deref(), Some("0000"));
        assert_eq!(got[1].id, "4711");
        assert_eq!(got[1].title, "吾輩は猫である");
        assert_eq!(got[1].published.as_deref(), Some("1999"));
        assert_eq!(got[1].ebook_status, None);
        assert_eq!(got[4].id, "");
        assert_eq!(got[8004].title, "Книга 7999");
    }
}

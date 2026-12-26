use std::collections::{HashMap, HashSet};

use plugin_toolkit::media::identity::canonicalize;
use plugin_toolkit::media::{
    best_state, AddRequest, ImportRequest, LibraryEntry, LibraryState, MediaBackend,
    MediaCapability, MediaError, MediaIdentity, MediaItem, MediaMutation, MediaScanRequest,
    MediaType, MediaUnit, ParityEntry, ParityRequest, RequestState, RequestStatus, RescanTarget,
    Scope, SeriesRef, SkipRequest, WantedSearchRequest,
};

use crate::api::{Book, Ll};
use crate::parity::{self, Availability};
use crate::{endpoint_db, tools};

#[derive(Debug, Clone)]
pub struct LlMedia {
    media_type: MediaType,
}

impl LlMedia {
    pub fn acquires(media_type: MediaType) -> Self {
        Self { media_type }
    }

    pub fn ll_type(&self) -> &'static str {
        ll_type(self.media_type)
    }

    async fn connect(&self) -> Result<Ll, MediaError> {
        let rows = endpoint_db::list()
            .map_err(|e| MediaError::Transport(format!("read endpoints: {e}")))?;
        let ep = rows
            .into_iter()
            .filter(|r| r.enabled)
            .min_by(|a, b| a.name.cmp(&b.name))
            .ok_or_else(|| MediaError::NotFound("no enabled lazylibrarian endpoint".into()))?;
        tools::connect(&ep.name).await.map_err(transport)
    }

    pub fn to_item(&self, b: Book) -> MediaItem {
        MediaItem {
            status: status_of(&b, self.media_type).map(str::to_string),
            id: b.id,
            title: b.title,
            path: None,
        }
    }
}

fn transport(e: plugin_toolkit::anyhow::Error) -> MediaError {
    MediaError::Transport(format!("{e:#}"))
}

fn ll_type(mt: MediaType) -> &'static str {
    match mt {
        MediaType::Audiobooks => "AudioBook",
        _ => "eBook",
    }
}

/// `getAllBooks` filter key for the format's status column.
fn status_key(mt: MediaType) -> &'static str {
    match mt {
        MediaType::Audiobooks => "audiostatus",
        _ => "status",
    }
}

fn status_of(b: &Book, mt: MediaType) -> Option<&str> {
    match mt {
        MediaType::Audiobooks => b.audio_status.as_deref(),
        MediaType::Ebooks => b.ebook_status.as_deref(),
        _ => None,
    }
}

pub fn request_state(status: Option<&str>) -> RequestState {
    match status.unwrap_or("Skipped") {
        "Open" | "Have" => RequestState::Imported,
        "Wanted" => RequestState::Wanted,
        "Snatched" | "Matched" => RequestState::Snatched,
        "Failed" => RequestState::Failed,
        "Ignored" => RequestState::Unmonitored,
        "Skipped" => RequestState::Skipped,
        _ => RequestState::Unknown,
    }
}

fn wanting(s: RequestState) -> bool {
    matches!(
        s,
        RequestState::Wanted
            | RequestState::Searching
            | RequestState::Snatched
            | RequestState::Downloading
    )
}

/// Sibling editions of one work share title and author but not BookID or ISBN,
/// so this is the key status aggregates over.
fn work_key(b: &Book) -> String {
    let author = b.author.as_deref().or(b.author_id.as_deref()).unwrap_or("");
    format!(
        "{}\u{1f}{}",
        b.title.trim().to_lowercase(),
        author.trim().to_lowercase()
    )
}

fn series(display: &str) -> Option<SeriesRef> {
    let first = display.split("<br>").next()?.trim();
    if first.is_empty() {
        return None;
    }
    Some(match first.rsplit_once('#') {
        Some((name, seq)) if !name.trim().is_empty() && !seq.trim().is_empty() => SeriesRef {
            name: name.trim().to_string(),
            sequence: Some(seq.trim().to_string()),
        },
        _ => SeriesRef {
            name: first.to_string(),
            sequence: None,
        },
    })
}

fn is_openlibrary(id: &str) -> bool {
    id.strip_prefix("OL")
        .and_then(|r| r.strip_suffix(['W', 'M']))
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
}

pub fn identity(b: &Book, mt: MediaType) -> MediaIdentity {
    let mut id = MediaIdentity {
        title: b.title.clone(),
        year: b
            .published
            .as_deref()
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse().ok())
            .filter(|y| *y > 0),
        external_ids: Vec::new(),
        series: b.series.as_deref().and_then(series),
    };
    if let Some(isbn) = &b.isbn {
        id = id.with_external_id("isbn", isbn, mt);
    }
    if is_openlibrary(&b.id) {
        id = id.with_external_id("openlibrary", &b.id, mt);
    }
    id
}

/// Every row of the work `wanted` names, the directly matched row first.
/// External ids win; the title is only a fallback, and an ambiguous title is
/// refused rather than acting on the wrong book.
fn resolve<'a>(
    wanted: &MediaIdentity,
    books: &'a [Book],
    mt: MediaType,
) -> Result<Vec<&'a Book>, MediaError> {
    let ids: Vec<_> = wanted.external_ids.iter().map(canonicalize).collect();
    let mut hits: Vec<&Book> = books
        .iter()
        .filter(|b| identity(b, mt).external_ids.iter().any(|e| ids.contains(e)))
        .collect();
    let title = wanted.title.trim();
    if hits.is_empty() && !title.is_empty() {
        hits = books
            .iter()
            .filter(|b| b.title.trim().eq_ignore_ascii_case(title))
            .collect();
    }
    let keys: HashSet<String> = hits.iter().map(|b| work_key(b)).collect();
    match keys.len() {
        0 => Err(MediaError::NotFound(format!(
            "no lazylibrarian book matches {:?}",
            wanted.title
        ))),
        1 => {
            let primary = hits[0];
            let mut rows = vec![primary];
            rows.extend(
                books
                    .iter()
                    .filter(|b| b.id != primary.id && keys.contains(&work_key(b))),
            );
            Ok(rows)
        }
        n => Err(MediaError::Other(format!(
            "{:?} matches {n} different lazylibrarian works; pass an isbn",
            wanted.title
        ))),
    }
}

fn aggregate(rows: &[&Book], mt: MediaType) -> RequestState {
    best_state(rows.iter().map(|b| request_state(status_of(b, mt))))
}

fn ids_detail(rows: &[&Book]) -> String {
    let ids: Vec<&str> = rows.iter().map(|b| b.id.as_str()).collect();
    format!("lazylibrarian ids {}", ids.join(","))
}

/// One `getAllBooks` per status, deduped by id: the catalog's bulk is
/// `Skipped`, so filtering server-side keeps reads to the rows that matter.
async fn fetch<'s>(
    ll: &Ll,
    key: &str,
    statuses: impl IntoIterator<Item = &'s str>,
    seen: &mut HashSet<String>,
    out: &mut Vec<Book>,
) -> Result<(), MediaError> {
    for status in statuses {
        for b in ll.books(&[(key, status)]).await.map_err(transport)? {
            if seen.insert(b.id.clone()) {
                out.push(b);
            }
        }
    }
    Ok(())
}

async fn rows_in(
    ll: &Ll,
    mt: MediaType,
    buckets: &[Availability],
) -> Result<Vec<Book>, MediaError> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for a in buckets {
        fetch(
            ll,
            status_key(mt),
            parity::statuses_for(*a),
            &mut seen,
            &mut out,
        )
        .await?;
    }
    Ok(out)
}

async fn catalog(ll: &Ll) -> Result<Vec<Book>, MediaError> {
    ll.books(&[]).await.map_err(transport)
}

fn group(books: &[Book]) -> Vec<Vec<&Book>> {
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Vec<&Book>> = Vec::new();
    for b in books {
        let i = *index.entry(work_key(b)).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[i].push(b);
    }
    groups
}

fn done(message: String) -> MediaMutation {
    MediaMutation {
        ok: true,
        message: Some(message),
    }
}

pub async fn list(ll: &Ll, mt: MediaType) -> Result<Vec<Book>, MediaError> {
    use Availability::{Have, Ignored, Wanted};
    rows_in(ll, mt, &[Have, Wanted, Ignored]).await
}

pub async fn held(ll: &Ll, mt: MediaType) -> Result<Vec<Book>, MediaError> {
    rows_in(ll, mt, &[Availability::Have]).await
}

pub async fn want(ll: &Ll, mt: MediaType, req: &AddRequest) -> Result<RequestStatus, MediaError> {
    let books = catalog(ll).await?;
    let rows = resolve(&req.identity, &books, mt)?;
    let state = aggregate(&rows, mt);
    let status = |state, detail: String| RequestStatus {
        identity: identity(rows[0], mt),
        state,
        active_release: None,
        detail: Some(detail),
    };
    if wanting(state) || state == RequestState::Imported {
        return Ok(status(
            state,
            format!("already {}; {}", state.as_str(), ids_detail(&rows)),
        ));
    }
    let (id, ty) = (rows[0].id.as_str(), ll_type(mt));
    if req.dry_run {
        return Ok(status(
            state,
            format!("dry run: would queueBook id={id} type={ty}"),
        ));
    }
    ll.queue_book(id, ty).await.map_err(transport)?;
    if req.search_now {
        ll.search_book(id, ty).await.map_err(transport)?;
        return Ok(status(
            RequestState::Searching,
            format!("queued and searching {id}"),
        ));
    }
    Ok(status(RequestState::Wanted, format!("queued {id}")))
}

pub async fn skip(ll: &Ll, mt: MediaType, req: &SkipRequest) -> Result<RequestStatus, MediaError> {
    let books = catalog(ll).await?;
    let rows = resolve(&req.identity, &books, mt)?;
    let ty = ll_type(mt);
    let targets: Vec<&Book> = rows
        .iter()
        .copied()
        .filter(|b| {
            let s = request_state(status_of(b, mt));
            wanting(s) || s == RequestState::Failed
        })
        .collect();
    let after = best_state(rows.iter().map(|b| {
        if targets.iter().any(|t| t.id == b.id) {
            RequestState::Skipped
        } else {
            request_state(status_of(b, mt))
        }
    }));
    let detail = if targets.is_empty() {
        format!("nothing wanted; {}", ids_detail(&rows))
    } else if req.dry_run {
        format!(
            "dry run: would unqueueBook {} type={ty}",
            ids_detail(&targets)
        )
    } else {
        for b in &targets {
            ll.unqueue_book(&b.id, ty).await.map_err(transport)?;
        }
        format!("unqueued {}", ids_detail(&targets))
    };
    Ok(RequestStatus {
        identity: identity(rows[0], mt),
        state: if req.dry_run {
            aggregate(&rows, mt)
        } else {
            after
        },
        active_release: None,
        detail: Some(detail),
    })
}

/// Held rows are read alongside wanted ones so a work wanted on one edition but
/// already imported on a sibling reports `imported`, not `wanted`.
pub async fn wanted_list(ll: &Ll, mt: MediaType) -> Result<Vec<RequestStatus>, MediaError> {
    let books = rows_in(ll, mt, &[Availability::Wanted, Availability::Have]).await?;
    Ok(group(&books)
        .into_iter()
        .filter(|g| g.iter().any(|b| wanting(request_state(status_of(b, mt)))))
        .map(|g| RequestStatus {
            identity: identity(g[0], mt),
            state: aggregate(&g, mt),
            active_release: None,
            detail: Some(ids_detail(&g)),
        })
        .collect())
}

pub async fn wanted_search(
    ll: &Ll,
    mt: MediaType,
    req: &WantedSearchRequest,
) -> Result<MediaMutation, MediaError> {
    let ty = ll_type(mt);
    if req.identities.is_empty() {
        if req.dry_run {
            return Ok(done(format!("dry run: would forceBookSearch type={ty}")));
        }
        ll.force_search(Some(ty)).await.map_err(transport)?;
        return Ok(done(format!("forceBookSearch type={ty} started")));
    }
    let books = catalog(ll).await?;
    let mut ids = Vec::new();
    for wanted in &req.identities {
        ids.push(resolve(wanted, &books, mt)?[0].id.clone());
    }
    if !req.dry_run {
        for id in &ids {
            ll.search_book(id, ty).await.map_err(transport)?;
        }
    }
    let verb = if req.dry_run {
        "dry run: would searchBook"
    } else {
        "searchBook"
    };
    Ok(done(format!("{verb} {} type={ty}", ids.join(","))))
}

/// `forceProcess` has no per-book filter, so an identity-scoped request imports
/// every completed download; that is a superset and never drops anything.
pub async fn import_trigger(ll: &Ll, req: &ImportRequest) -> Result<MediaMutation, MediaError> {
    let scope = if req.identity.is_some() {
        " (lazylibrarian imports all completed downloads, not one book)"
    } else {
        ""
    };
    if req.dry_run {
        return Ok(done(format!("dry run: would forceProcess{scope}")));
    }
    ll.force_process(None, false).await.map_err(transport)?;
    Ok(done(format!("forceProcess done{scope}")))
}

async fn scan_scope(
    ll: &Ll,
    mt: MediaType,
    scope: &Scope,
    dry_run: bool,
) -> Result<MediaMutation, MediaError> {
    let ty = ll_type(mt);
    let (author, dir) = match scope {
        Scope::All => (None, None),
        Scope::Path(p) => (None, Some(p.as_str())),
        Scope::Item(wanted) => {
            let books = catalog(ll).await?;
            let author = resolve(wanted, &books, mt)?[0]
                .author_id
                .clone()
                .ok_or_else(|| {
                    MediaError::Other(format!("{:?} has no lazylibrarian author id", wanted.title))
                })?;
            return scan_with(ll, ty, Some(&author), None, dry_run).await;
        }
        Scope::Library(_) => {
            return Err(MediaError::Other(
                "lazylibrarian has no library sections; scan all, a path or an item".into(),
            ))
        }
    };
    scan_with(ll, ty, author, dir, dry_run).await
}

async fn scan_with(
    ll: &Ll,
    ty: &str,
    author: Option<&str>,
    dir: Option<&str>,
    dry_run: bool,
) -> Result<MediaMutation, MediaError> {
    let what = format!(
        "{ty} scan{}{}",
        author.map(|a| format!(" author={a}")).unwrap_or_default(),
        dir.map(|d| format!(" dir={d}")).unwrap_or_default()
    );
    if dry_run {
        return Ok(done(format!("dry run: would start {what}")));
    }
    ll.scan(ty, author, dir).await.map_err(transport)?;
    Ok(done(format!("started {what}")))
}

pub async fn scan(
    ll: &Ll,
    mt: MediaType,
    req: &MediaScanRequest,
) -> Result<MediaMutation, MediaError> {
    scan_scope(ll, mt, &req.scope, req.dry_run).await
}

/// LazyLibrarian scans directories, so a file path rescans its parent.
pub async fn rescan(ll: &Ll, mt: MediaType, t: &RescanTarget) -> Result<MediaMutation, MediaError> {
    let path = t.new_path.as_deref().or(t.old_path.as_deref());
    if let Some(p) = path {
        let dir = std::path::Path::new(p)
            .parent()
            .and_then(|d| d.to_str())
            .filter(|d| !d.is_empty())
            .unwrap_or(p);
        return scan_with(ll, ll_type(mt), None, Some(dir), false).await;
    }
    if t.external_ids.is_empty() {
        return Err(MediaError::Other(
            "rescan target names no path or id".into(),
        ));
    }
    let wanted = MediaIdentity {
        title: t.title.clone().unwrap_or_default(),
        year: None,
        external_ids: t.external_ids.clone(),
        series: None,
    };
    scan_scope(ll, mt, &Scope::Item(wanted), false).await
}

pub async fn library_state(
    ll: &Ll,
    mt: MediaType,
    scope: &Scope,
) -> Result<LibraryState, MediaError> {
    let books = match scope {
        Scope::All => held(ll, mt).await?,
        Scope::Item(wanted) => {
            let all = catalog(ll).await?;
            resolve(wanted, &all, mt)?
                .into_iter()
                .filter(|b| parity::availability(status_of(b, mt)) == Availability::Have)
                .cloned()
                .collect()
        }
        Scope::Path(_) | Scope::Library(_) => {
            return Err(MediaError::Other(
                "lazylibrarian reports state for all or one item only".into(),
            ))
        }
    };
    let items: Vec<LibraryEntry> = group(&books)
        .into_iter()
        .map(|g| LibraryEntry {
            identity: identity(g[0], mt),
            id: Some(g[0].id.clone()),
            editions: Vec::new(),
        })
        .collect();
    Ok(LibraryState {
        item_count: items.len() as u64,
        items,
    })
}

fn token_format(token: &str) -> Option<MediaType> {
    match token.trim().to_ascii_lowercase().as_str() {
        "ebook" | "ebooks" | "epub" | "mobi" | "azw" | "azw3" | "pdf" => Some(MediaType::Ebooks),
        "audiobook" | "audiobooks" | "m4b" | "m4a" | "mp3" | "flac" | "aac" | "ogg" => {
            Some(MediaType::Audiobooks)
        }
        _ => None,
    }
}

/// A gap is a work held in one format and not the other, judged across every
/// sibling edition: the ebook may be held on one row and the audiobook on another.
pub async fn parity(
    ll: &Ll,
    mt: MediaType,
    req: &ParityRequest,
) -> Result<Vec<ParityEntry>, MediaError> {
    let (mut seen, mut books) = (HashSet::new(), Vec::new());
    for f in [MediaType::Ebooks, MediaType::Audiobooks] {
        fetch(
            ll,
            status_key(f),
            parity::statuses_for(Availability::Have),
            &mut seen,
            &mut books,
        )
        .await?;
    }
    let tokens: Vec<String> = if req.formats.is_empty() {
        vec!["ebook".into(), "audiobook".into()]
    } else {
        req.formats.clone()
    };
    Ok(group(&books)
        .into_iter()
        .filter_map(|g| {
            let has = |f| {
                g.iter()
                    .any(|b| parity::availability(status_of(b, f)) == Availability::Have)
            };
            let (mut held, mut missing) = (Vec::new(), Vec::new());
            for t in &tokens {
                match token_format(t) {
                    Some(f) if has(f) => held.push(t.clone()),
                    Some(_) => missing.push(t.clone()),
                    None => {}
                }
            }
            (!held.is_empty() && !missing.is_empty()).then(|| ParityEntry {
                identity: identity(g[0], mt),
                held,
                missing,
            })
        })
        .collect())
}

pub fn units(books: Vec<Book>, media_type: MediaType) -> Vec<MediaUnit> {
    books
        .into_iter()
        .filter_map(|b| to_unit(b, media_type))
        .collect()
}

pub fn to_unit(b: Book, media_type: MediaType) -> Option<MediaUnit> {
    if !matches!(media_type, MediaType::Ebooks | MediaType::Audiobooks)
        || b.title.is_empty()
        || parity::availability(status_of(&b, media_type)) != Availability::Have
    {
        return None;
    }
    Some(MediaUnit {
        media_type,
        identity: identity(&b, media_type),
        variants: Vec::new(),
        sources: Vec::new(),
        downloaded_by: vec!["lazylibrarian".to_string()],
        served_by: Vec::new(),
    })
}

#[plugin_toolkit::orca_async]
impl MediaBackend for LlMedia {
    fn name(&self) -> &str {
        "lazylibrarian"
    }
    fn media_type(&self) -> MediaType {
        self.media_type
    }
    fn capabilities(&self) -> Vec<MediaCapability> {
        use MediaCapability as C;
        vec![
            C::DownloadedBy,
            C::List,
            C::Search,
            C::LibraryAdd,
            C::Units,
            C::Status,
            C::LibraryState,
            C::Scan,
            C::Rescan,
            C::Want,
            C::Skip,
            C::WantedList,
            C::WantedSearch,
            C::ImportTrigger,
            C::Parity,
        ]
    }
    fn endpoint(&self) -> String {
        String::new()
    }

    async fn list(&self) -> Result<Vec<MediaItem>, MediaError> {
        let books = list(&self.connect().await?, self.media_type).await?;
        Ok(books.into_iter().map(|b| self.to_item(b)).collect())
    }

    async fn search(&self, query: &str) -> Result<Vec<MediaItem>, MediaError> {
        let books = self
            .connect()
            .await?
            .find_books(query)
            .await
            .map_err(transport)?;
        Ok(books.into_iter().map(|b| self.to_item(b)).collect())
    }

    async fn library_add(&self, item_ref: &str) -> Result<MediaMutation, MediaError> {
        let ty = self.ll_type();
        self.connect()
            .await?
            .queue_book(item_ref, ty)
            .await
            .map_err(transport)?;
        Ok(done(format!("queueBook id={item_ref} type={ty}")))
    }

    async fn units(&self) -> Result<Vec<MediaUnit>, MediaError> {
        let books = held(&self.connect().await?, self.media_type).await?;
        Ok(units(books, self.media_type))
    }

    async fn rescan(&self, target: &RescanTarget) -> Result<MediaMutation, MediaError> {
        rescan(&self.connect().await?, self.media_type, target).await
    }

    async fn scan(&self, req: &MediaScanRequest) -> Result<MediaMutation, MediaError> {
        scan(&self.connect().await?, self.media_type, req).await
    }

    async fn library_state(&self, scope: &Scope) -> Result<LibraryState, MediaError> {
        library_state(&self.connect().await?, self.media_type, scope).await
    }

    async fn want(&self, req: &AddRequest) -> Result<RequestStatus, MediaError> {
        want(&self.connect().await?, self.media_type, req).await
    }

    async fn skip(&self, req: &SkipRequest) -> Result<RequestStatus, MediaError> {
        skip(&self.connect().await?, self.media_type, req).await
    }

    async fn wanted_list(&self) -> Result<Vec<RequestStatus>, MediaError> {
        wanted_list(&self.connect().await?, self.media_type).await
    }

    async fn wanted_search(&self, req: &WantedSearchRequest) -> Result<MediaMutation, MediaError> {
        wanted_search(&self.connect().await?, self.media_type, req).await
    }

    async fn import_trigger(&self, req: &ImportRequest) -> Result<MediaMutation, MediaError> {
        import_trigger(&self.connect().await?, req).await
    }

    async fn parity(&self, req: &ParityRequest) -> Result<Vec<ParityEntry>, MediaError> {
        parity(&self.connect().await?, self.media_type, req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{block, ll, serve};
    use plugin_toolkit::media::ExternalId;
    use plugin_toolkit::serde_json::{json, Value};

    fn row(id: &str, title: &str, isbn: &str, ebook: &str, audio: &str) -> Value {
        json!({"BookID": id, "BookName": title, "AuthorID": "A1", "AuthorName": "Brandon Sanderson",
               "BookIsbn": isbn, "Status": ebook, "AudioStatus": audio})
    }

    fn fixture() -> Vec<Value> {
        vec![
            row("B1", "Elantris", "9780765350374", "Skipped", "Skipped"),
            row("B2", "elantris", "", "Skipped", "Open"),
            row("B3", "Warbreaker", "9780765360038", "Wanted", "Skipped"),
            row("B4", "Warbreaker", "", "Open", "Skipped"),
            row("B5", "Mistborn", "9780765350381", "Snatched", "Wanted"),
            row("OL7W", "Skyward", "", "Open", "Skipped"),
        ]
    }

    /// Answers `getAllBooks` like LazyLibrarian: filtered by `status` /
    /// `audiostatus` when given; every other command answers `OK`.
    fn route(rows: Vec<Value>) -> impl Fn(&str) -> Option<(u16, String)> {
        move |q: &str| {
            if !q.starts_with("cmd=getAllBooks") {
                return Some((200, "OK".into()));
            }
            let filter = q.split('&').find_map(|kv| {
                let (k, v) = kv.split_once('=')?;
                match k {
                    "status" => Some(("Status", v.to_string())),
                    "audiostatus" => Some(("AudioStatus", v.to_string())),
                    _ => None,
                }
            });
            let out: Vec<&Value> = rows
                .iter()
                .filter(|r| filter.as_ref().is_none_or(|(k, v)| r[*k] == json!(v)))
                .collect();
            Some((200, json!(out).to_string()))
        }
    }

    fn isbn(title: &str, id: &str) -> MediaIdentity {
        MediaIdentity {
            title: title.into(),
            year: None,
            external_ids: vec![ExternalId {
                source: "isbn".into(),
                id: id.into(),
            }],
            series: None,
        }
    }

    fn titled(title: &str) -> MediaIdentity {
        MediaIdentity {
            title: title.into(),
            year: None,
            external_ids: Vec::new(),
            series: None,
        }
    }

    fn writes(calls: &[String]) -> Vec<String> {
        calls
            .iter()
            .filter(|c| !c.starts_with("cmd=getAllBooks"))
            .cloned()
            .collect()
    }

    fn add(identity: MediaIdentity, search_now: bool, dry_run: bool) -> AddRequest {
        AddRequest {
            identity,
            quality: Default::default(),
            search_now,
            dry_run,
        }
    }

    #[test]
    fn facet_advertises_every_implemented_verb() {
        let m = LlMedia::acquires(MediaType::Ebooks);
        assert_eq!(m.name(), "lazylibrarian");
        assert_eq!(m.media_type(), MediaType::Ebooks);
        use MediaCapability as C;
        for cap in [
            C::DownloadedBy,
            C::List,
            C::Units,
            C::Status,
            C::LibraryState,
            C::Scan,
            C::Rescan,
            C::Want,
            C::Skip,
            C::WantedList,
            C::WantedSearch,
            C::ImportTrigger,
            C::Parity,
        ] {
            assert!(m.supports(cap), "missing {cap:?}");
        }
        assert_eq!(
            LlMedia::acquires(MediaType::Audiobooks).ll_type(),
            "AudioBook"
        );
        assert_eq!(m.ll_type(), "eBook");
    }

    #[test]
    fn statuses_normalize_and_series_parse() {
        assert_eq!(request_state(Some("Open")), RequestState::Imported);
        assert_eq!(request_state(Some("Matched")), RequestState::Snatched);
        assert_eq!(request_state(Some("Ignored")), RequestState::Unmonitored);
        assert_eq!(request_state(None), RequestState::Skipped);
        assert_eq!(request_state(Some("Weird")), RequestState::Unknown);
        let s = series("The Stormlight Archive #2.5<br>Cosmere #9").unwrap();
        assert_eq!(s.name, "The Stormlight Archive");
        assert_eq!(s.sequence.as_deref(), Some("2.5"));
        assert_eq!(series("Standalone").unwrap().sequence, None);
        assert!(series("").is_none());
        assert!(is_openlibrary("OL123W") && !is_openlibrary("OLW") && !is_openlibrary("GB1"));
    }

    #[test]
    fn want_queues_the_matched_row_and_can_search_now() {
        let (mut a, mut b) = (None, None);
        let calls = serve(route(fixture()), || {
            a = Some(
                block(want(
                    &ll(),
                    MediaType::Ebooks,
                    &add(isbn("x", "0765350378"), false, false),
                ))
                .unwrap(),
            );
            b = Some(
                block(want(
                    &ll(),
                    MediaType::Ebooks,
                    &add(isbn("x", "9780765350374"), true, false),
                ))
                .unwrap(),
            );
        });
        assert_eq!(a.unwrap().state, RequestState::Wanted);
        assert_eq!(b.unwrap().state, RequestState::Searching);
        assert_eq!(
            writes(&calls),
            [
                "cmd=queueBook&id=B1&type=eBook",
                "cmd=queueBook&id=B1&type=eBook",
                "cmd=searchBook&id=B1&type=eBook"
            ]
        );
    }

    #[test]
    fn want_sees_a_sibling_edition_already_held() {
        let mut got = None;
        let calls = serve(route(fixture()), || {
            got = Some(
                block(want(
                    &ll(),
                    MediaType::Audiobooks,
                    &add(isbn("Elantris", "9780765350374"), true, false),
                ))
                .unwrap(),
            );
        });
        let got = got.unwrap();
        assert_eq!(got.state, RequestState::Imported, "{:?}", got.detail);
        assert!(writes(&calls).is_empty(), "{calls:?}");
    }

    #[test]
    fn want_dry_run_changes_nothing() {
        let mut got = None;
        let calls = serve(route(fixture()), || {
            got = Some(
                block(want(
                    &ll(),
                    MediaType::Ebooks,
                    &add(titled("Elantris"), true, true),
                ))
                .unwrap(),
            );
        });
        let got = got.unwrap();
        assert_eq!(got.state, RequestState::Skipped);
        assert!(got.detail.unwrap().contains("dry run"));
        assert!(writes(&calls).is_empty(), "{calls:?}");
    }

    #[test]
    fn unknown_or_ambiguous_identities_are_refused() {
        let mut rows = fixture();
        rows.push(json!({"BookID": "X1", "BookName": "Elantris", "AuthorName": "Someone Else"}));
        let mut errs = Vec::new();
        let calls = serve(route(rows), || {
            errs.push(
                block(want(
                    &ll(),
                    MediaType::Ebooks,
                    &add(titled("Nope"), false, false),
                ))
                .unwrap_err(),
            );
            errs.push(
                block(want(
                    &ll(),
                    MediaType::Ebooks,
                    &add(titled("Elantris"), false, false),
                ))
                .unwrap_err(),
            );
        });
        assert!(matches!(errs[0], MediaError::NotFound(_)), "{}", errs[0]);
        assert!(errs[1].to_string().contains("2 different"), "{}", errs[1]);
        assert!(writes(&calls).is_empty());
    }

    #[test]
    fn skip_unqueues_every_wanting_sibling() {
        let (mut real, mut dry) = (None, None);
        let calls = serve(route(fixture()), || {
            let req = |dry_run| SkipRequest {
                identity: titled("Warbreaker"),
                dry_run,
            };
            dry = Some(block(skip(&ll(), MediaType::Ebooks, &req(true))).unwrap());
            real = Some(block(skip(&ll(), MediaType::Ebooks, &req(false))).unwrap());
        });
        assert_eq!(dry.unwrap().state, RequestState::Imported);
        assert_eq!(real.unwrap().state, RequestState::Imported);
        assert_eq!(writes(&calls), ["cmd=unqueueBook&id=B3&type=eBook"]);
    }

    #[test]
    fn wanted_list_filters_server_side_and_aggregates_siblings() {
        let mut got = Vec::new();
        let calls = serve(route(fixture()), || {
            got = block(wanted_list(&ll(), MediaType::Ebooks)).unwrap();
        });
        assert_eq!(
            calls,
            [
                "cmd=getAllBooks&status=Wanted",
                "cmd=getAllBooks&status=Snatched",
                "cmd=getAllBooks&status=Matched",
                "cmd=getAllBooks&status=Open",
                "cmd=getAllBooks&status=Have"
            ]
        );
        let states: Vec<(&str, RequestState)> = got
            .iter()
            .map(|s| (s.identity.title.as_str(), s.state))
            .collect();
        assert_eq!(
            states,
            [
                ("Warbreaker", RequestState::Imported),
                ("Mistborn", RequestState::Snatched)
            ]
        );
    }

    #[test]
    fn list_and_units_never_pull_the_skipped_bulk() {
        let (mut items, mut got) = (Vec::new(), Vec::new());
        let calls = serve(route(fixture()), || {
            items = block(list(&ll(), MediaType::Audiobooks)).unwrap();
            got = units(
                block(held(&ll(), MediaType::Ebooks)).unwrap(),
                MediaType::Ebooks,
            );
        });
        assert!(
            calls
                .iter()
                .all(|c| c.contains("status=") && !c.contains("Skipped")),
            "{calls:?}"
        );
        let ids: Vec<&str> = items.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["B2", "B5"]);
        let titles: Vec<&str> = got.iter().map(|u| u.identity.title.as_str()).collect();
        assert_eq!(titles, ["Warbreaker", "Skyward"]);
        assert!(got[1]
            .identity
            .external_ids
            .iter()
            .any(|e| e.source == "openlibrary"));
    }

    #[test]
    fn units_carry_isbn_year_and_series() {
        let b = crate::api::parse_book(&json!({
            "BookID": "B1", "BookName": "The Way of Kings", "BookIsbn": "0-7653-2635-5",
            "BookDate": "2010-08-31", "Status": "Open", "SeriesDisplay": "The Stormlight Archive #1"
        }));
        let u = to_unit(b.clone(), MediaType::Ebooks).unwrap();
        assert_eq!(u.identity.year, Some(2010));
        assert_eq!(u.downloaded_by, ["lazylibrarian"]);
        assert_eq!(u.identity.series.unwrap().sequence.as_deref(), Some("1"));
        assert!(u
            .identity
            .external_ids
            .iter()
            .any(|e| e.source == "isbn" && e.id == "9780765326355"));
        assert!(to_unit(b.clone(), MediaType::Audiobooks).is_none());
        assert!(to_unit(b, MediaType::Movies).is_none());
    }

    #[test]
    fn wanted_search_runs_all_or_per_identity() {
        let calls = serve(route(fixture()), || {
            let req = |identities, dry_run| WantedSearchRequest {
                identities,
                dry_run,
            };
            block(wanted_search(
                &ll(),
                MediaType::Audiobooks,
                &req(vec![], true),
            ))
            .unwrap();
            block(wanted_search(
                &ll(),
                MediaType::Audiobooks,
                &req(vec![], false),
            ))
            .unwrap();
            block(wanted_search(
                &ll(),
                MediaType::Ebooks,
                &req(vec![titled("Mistborn")], false),
            ))
            .unwrap();
        });
        assert_eq!(
            writes(&calls),
            [
                "cmd=forceBookSearch&type=AudioBook",
                "cmd=searchBook&id=B5&type=eBook"
            ]
        );
    }

    #[test]
    fn import_trigger_processes_and_honours_dry_run() {
        let mut msg = None;
        let calls = serve(route(vec![]), || {
            let req = |identity, dry_run| ImportRequest { identity, dry_run };
            block(import_trigger(&ll(), &req(None, true))).unwrap();
            msg = block(import_trigger(&ll(), &req(Some(titled("x")), false)))
                .unwrap()
                .message;
        });
        assert_eq!(calls, ["cmd=forceProcess"]);
        assert!(msg.unwrap().contains("all completed downloads"));
    }

    #[test]
    fn scan_maps_each_scope() {
        let mut err = None;
        let calls = serve(route(fixture()), || {
            let req = |scope, dry_run| MediaScanRequest { scope, dry_run };
            block(scan(&ll(), MediaType::Ebooks, &req(Scope::All, true))).unwrap();
            block(scan(&ll(), MediaType::Ebooks, &req(Scope::All, false))).unwrap();
            block(scan(
                &ll(),
                MediaType::Audiobooks,
                &req(Scope::Path("/books".into()), false),
            ))
            .unwrap();
            block(scan(
                &ll(),
                MediaType::Ebooks,
                &req(Scope::Item(titled("Mistborn")), false),
            ))
            .unwrap();
            err = block(scan(
                &ll(),
                MediaType::Ebooks,
                &req(Scope::Library("1".into()), false),
            ))
            .err();
        });
        assert_eq!(
            writes(&calls),
            [
                "cmd=forceLibraryScan",
                "cmd=forceAudioBookScan&dir=%2Fbooks",
                "cmd=forceLibraryScan&id=A1"
            ]
        );
        assert!(err.is_some());
    }

    #[test]
    fn rescan_targets_the_changed_files_directory() {
        let calls = serve(route(fixture()), || {
            let t = RescanTarget {
                change: plugin_toolkit::media::PathChange::Replaced,
                external_ids: Vec::new(),
                old_path: Some("/books/A/old.epub".into()),
                new_path: Some("/books/A/new.epub".into()),
                title: None,
            };
            block(rescan(&ll(), MediaType::Ebooks, &t)).unwrap();
        });
        assert_eq!(calls, ["cmd=forceLibraryScan&dir=%2Fbooks%2FA"]);
    }

    #[test]
    fn library_state_groups_held_editions() {
        let mut st = None;
        serve(route(fixture()), || {
            st = Some(block(library_state(&ll(), MediaType::Ebooks, &Scope::All)).unwrap());
        });
        let st = st.unwrap();
        assert_eq!(st.item_count, 2);
        assert_eq!(st.items[0].id.as_deref(), Some("B4"));
    }

    #[test]
    fn parity_spans_sibling_editions_and_maps_tokens() {
        let (mut all, mut tokens) = (Vec::new(), Vec::new());
        let calls = serve(route(fixture()), || {
            all = block(parity(&ll(), MediaType::Ebooks, &ParityRequest::default())).unwrap();
            tokens = block(parity(
                &ll(),
                MediaType::Ebooks,
                &ParityRequest {
                    formats: vec!["epub".into(), "m4b".into(), "cbz".into()],
                },
            ))
            .unwrap();
        });
        assert!(calls
            .iter()
            .all(|c| !c.contains("Skipped") && c.contains("status=")));
        let rows: Vec<(&str, &[String], &[String])> = all
            .iter()
            .map(|p| {
                (
                    p.identity.title.as_str(),
                    p.held.as_slice(),
                    p.missing.as_slice(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (
                    "Warbreaker",
                    &["ebook".to_string()][..],
                    &["audiobook".to_string()][..]
                ),
                (
                    "Skyward",
                    &["ebook".to_string()][..],
                    &["audiobook".to_string()][..]
                ),
                (
                    "elantris",
                    &["audiobook".to_string()][..],
                    &["ebook".to_string()][..]
                ),
            ]
        );
        assert_eq!(tokens[0].held, ["epub"]);
        assert_eq!(tokens[0].missing, ["m4b"]);
    }
}

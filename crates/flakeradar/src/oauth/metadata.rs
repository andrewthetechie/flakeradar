//! Client ID Metadata Documents: a client whose `client_id` is a URL.
//!
//! The URL comes from outside, so the fetch is narrow: `https` only, an
//! asynchronous name lookup whose every address must be public, a connection to
//! the address that was checked, no redirects, [`DOCUMENT_MAX`] bytes and
//! [`FETCH_TIMEOUT`].

// Rust guideline compliant 2026-07-21

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use flakeradar_db::oauth::Client;
use hickory_resolver::TokioResolver;
use hickory_resolver::config::ResolveHosts;
use reqwest::Url;
use reqwest::header::{ACCEPT, CACHE_CONTROL};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::Instrument as _;

use crate::BoxFuture;
use crate::oauth::{address, redirect};
use crate::telemetry::spans::{self, Peer};

/// The largest document read.
pub const DOCUMENT_MAX: usize = 64 * 1024;

/// How long the lookup and the fetch may take together.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Documents looked up and fetched at once, so a client naming slow hosts
/// holds only this many lookups and connections.
pub const FETCHES: usize = 8;

/// The longest `client_id` URL.
pub const CLIENT_ID_MAX: usize = 512;

/// The longest client name kept.
pub const NAME_MAX: usize = 100;

/// The longest client home page kept.
pub const URI_MAX: usize = 512;

/// The most redirect URIs a document may list.
const REDIRECTS_MAX: usize = 20;

/// The longest a document is remembered, whatever its `Cache-Control` says.
const CACHE_SECONDS: i64 = 5 * 60;

/// How many documents are remembered at once.
const CACHE_ENTRIES: usize = 256;

/// Why a document gave no client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MetadataError {
    /// The `client_id` is not a URL a document may live at.
    #[error("the client_id is not a usable https URL")]
    Url,
    /// The name resolves to nothing, or to an address that is not public.
    #[error("the host of the client_id is not a public host")]
    Address,
    /// The host did not answer in time.
    #[error("the document could not be fetched in time")]
    Timeout,
    /// [`FETCHES`] other fetches are under way.
    #[error("too many documents are being fetched")]
    Busy,
    /// The connection or the response failed.
    #[error("the document could not be fetched")]
    Unreachable,
    /// The answer was not 200, which includes every redirect.
    #[error("the document's URL did not answer 200")]
    Status,
    /// The document is over [`DOCUMENT_MAX`].
    #[error("the document is too large")]
    TooLarge,
    /// The document is not a client this server accepts.
    #[error("the document does not describe a usable public client")]
    Document,
}

/// Looks a host name up.
pub trait Resolve: fmt::Debug + Send + Sync {
    /// Every address of `host`.
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>>;
}

/// The system's resolver, read from `/etc/resolv.conf` and `/etc/hosts`.
///
/// The lookup is asynchronous and cancellable: the request deadline drops it
/// with no thread left behind, and a name that never answers holds nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolve;

impl Resolve for SystemResolve {
    fn resolve<'a>(&'a self, host: &'a str, _port: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let mut builder = TokioResolver::builder_tokio().map_err(io::Error::other)?;
            builder.options_mut().use_hosts_file = ResolveHosts::Always;
            let resolver = builder.build().map_err(io::Error::other)?;
            let found = resolver.lookup_ip(host).await.map_err(io::Error::other)?;
            Ok(found.iter().collect())
        })
    }
}

/// One answer of a [`Transport`].
#[derive(Debug, Clone)]
pub struct Fetched {
    /// The status code.
    pub status: u16,
    /// The `Cache-Control` header.
    pub cache_control: Option<String>,
    /// The body, at most [`DOCUMENT_MAX`] bytes.
    pub body: Vec<u8>,
}

/// Sends one `GET` to an address that has already been checked.
pub trait Transport: fmt::Debug + Send + Sync {
    /// Fetches `url` over a connection to `address`, following no redirect.
    fn get<'a>(
        &'a self,
        url: &'a Url,
        address: SocketAddr,
    ) -> BoxFuture<'a, Result<Fetched, MetadataError>>;
}

/// The HTTP client the server fetches documents with.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpTransport;

impl Transport for HttpTransport {
    fn get<'a>(
        &'a self,
        url: &'a Url,
        address: SocketAddr,
    ) -> BoxFuture<'a, Result<Fetched, MetadataError>> {
        let span = spans::outbound(&reqwest::Method::GET, Peer::OauthMetadata, Some(url), None);
        let guard = spans::OutboundGuard::new(&span);
        Box::pin(
            async move {
                let failed = |error: reqwest::Error| {
                    tracing::debug!(
                        name: "oauth.metadata.transport_failed",
                        error = %error.without_url(),
                        "fetching a client metadata document failed",
                    );
                    MetadataError::Unreachable
                };
                let host = url.host_str().ok_or(MetadataError::Url)?;
                // A proxy would look the name up again, past the check.
                let client = match reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .resolve(host, address)
                    .timeout(FETCH_TIMEOUT)
                    .user_agent(format!("flakeradar/{}", env!("CARGO_PKG_VERSION")))
                    .build()
                {
                    Ok(client) => client,
                    Err(error) => {
                        guard.finish(None);
                        return Err(failed(error));
                    }
                };
                let mut response = match client
                    .get(url.clone())
                    .header(ACCEPT, "application/json")
                    .send()
                    .await
                {
                    Ok(response) => response,
                    Err(error) => {
                        guard.finish(None);
                        return Err(failed(error));
                    }
                };
                let status = response.status().as_u16();
                if response
                    .content_length()
                    .is_some_and(|length| length > DOCUMENT_MAX as u64)
                {
                    guard.fail(Some(status), "too_large");
                    return Err(MetadataError::TooLarge);
                }
                let cache_control = response
                    .headers()
                    .get(CACHE_CONTROL)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|error| {
                    guard.fail(Some(status), "transport");
                    failed(error)
                })? {
                    if body.len() + chunk.len() > DOCUMENT_MAX {
                        guard.fail(Some(status), "too_large");
                        return Err(MetadataError::TooLarge);
                    }
                    body.extend_from_slice(&chunk);
                }
                guard.finish(Some(status));
                Ok(Fetched {
                    status,
                    cache_control,
                    body,
                })
            }
            .instrument(span),
        )
    }
}

/// Fetches, checks and briefly remembers client metadata documents.
pub struct MetadataClient {
    resolver: Arc<dyn Resolve>,
    transport: Arc<dyn Transport>,
    cache: Mutex<HashMap<String, (DateTime<FixedOffset>, Client)>>,
    fetching: Arc<Semaphore>,
}

impl fmt::Debug for MetadataClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetadataClient")
            .field("resolver", &self.resolver)
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

impl Default for MetadataClient {
    fn default() -> Self {
        Self::new(Arc::new(SystemResolve), Arc::new(HttpTransport))
    }
}

impl MetadataClient {
    /// A client that looks names up with `resolver` and fetches with `transport`.
    #[must_use]
    pub fn new(resolver: Arc<dyn Resolve>, transport: Arc<dyn Transport>) -> Self {
        Self {
            resolver,
            transport,
            cache: Mutex::default(),
            fetching: Arc::new(Semaphore::new(FETCHES)),
        }
    }

    /// The client the document at `client_id` describes, at the instant `now`.
    ///
    /// # Errors
    ///
    /// Returns [`MetadataError`] saying which rule the URL, its host or the
    /// document broke.
    pub async fn client(
        &self,
        client_id: &str,
        now: DateTime<FixedOffset>,
    ) -> Result<Client, MetadataError> {
        let url = document_url(client_id)?;
        if let Some((until, client)) = self.cache().get(client_id)
            && *until > now
        {
            return Ok(client.clone());
        }
        let permit = Arc::clone(&self.fetching)
            .try_acquire_owned()
            .map_err(|_full| MetadataError::Busy)?;
        let fetched = tokio::time::timeout(FETCH_TIMEOUT, self.fetch(&url, permit))
            .await
            .map_err(|_elapsed| MetadataError::Timeout)??;
        if fetched.status != 200 {
            return Err(MetadataError::Status);
        }
        if fetched.body.len() > DOCUMENT_MAX {
            return Err(MetadataError::TooLarge);
        }
        let client = parse(client_id, &fetched.body)?;
        let lifetime = lifetime(fetched.cache_control.as_deref());
        if lifetime > 0 {
            let mut cache = self.cache();
            if cache.len() >= CACHE_ENTRIES {
                cache.clear();
            }
            let _ = cache.insert(
                client_id.to_owned(),
                (now + chrono::Duration::seconds(lifetime), client.clone()),
            );
        }
        Ok(client)
    }

    /// Whether the document of `client_id` can be answered without a fetch.
    #[must_use]
    pub fn is_remembered(&self, client_id: &str, now: DateTime<FixedOffset>) -> bool {
        self.remembered_name(client_id, now).is_some()
    }

    /// The name in the remembered document of `client_id`, if there is one.
    #[must_use]
    pub fn remembered_name(&self, client_id: &str, now: DateTime<FixedOffset>) -> Option<String> {
        self.cache()
            .get(client_id)
            .filter(|(until, _)| *until > now)
            .map(|(_, client)| client.name.clone())
    }

    /// The remembered documents.
    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, (DateTime<FixedOffset>, Client)>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Looks the host up once, checks every address, then connects to one.
    async fn fetch(
        &self,
        url: &Url,
        _permit: OwnedSemaphorePermit,
    ) -> Result<Fetched, MetadataError> {
        let port = url.port_or_known_default().ok_or(MetadataError::Url)?;
        let host = url.host_str().ok_or(MetadataError::Url)?;
        let literal = host.trim_start_matches('[').trim_end_matches(']');
        let mut addresses = if let Ok(address) = literal.parse::<IpAddr>() {
            vec![address]
        } else {
            // The permit stays in this future, so the request deadline drops
            // the lookup and the permit together.
            self.resolver
                .resolve(host, port)
                .await
                .map_err(|_error| MetadataError::Unreachable)?
        };
        if addresses.is_empty() || !addresses.iter().copied().all(address::is_public) {
            return Err(MetadataError::Address);
        }
        // IPv4 first: a host without an IPv6 route would fail on the others.
        addresses.sort_by_key(IpAddr::is_ipv6);
        let mut failure = MetadataError::Unreachable;
        for address in addresses {
            match self
                .transport
                .get(url, SocketAddr::new(address, port))
                .await
            {
                Err(MetadataError::Unreachable) => failure = MetadataError::Unreachable,
                answer => return answer,
            }
        }
        Err(failure)
    }
}

/// The URL `client_id` names, when a document may live there.
fn document_url(client_id: &str) -> Result<Url, MetadataError> {
    let url = Url::parse(client_id).map_err(|_error| MetadataError::Url)?;
    // `as_str` differs from the input when parsing normalized anything, such as
    // dot segments, so one document has one `client_id`.
    let usable = client_id.len() <= CLIENT_ID_MAX
        && url.scheme() == "https"
        && url.as_str() == client_id
        // Only the HTTPS port, so the server cannot be aimed at other services.
        && url.port().is_none()
        && url.path() != "/"
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| !host.ends_with('.'));
    usable.then_some(url).ok_or(MetadataError::Url)
}

/// How many seconds a document with this `Cache-Control` is remembered.
fn lifetime(cache_control: Option<&str>) -> i64 {
    let mut seconds = CACHE_SECONDS;
    for directive in cache_control.unwrap_or_default().split(',') {
        let directive = directive.trim().to_ascii_lowercase();
        if directive == "no-store" || directive == "no-cache" {
            return 0;
        }
        if let Some(age) = directive.strip_prefix("max-age=") {
            seconds = age.parse().map_or(0, |age: i64| age.clamp(0, seconds));
        }
    }
    seconds
}

/// Whether `c` is in Unicode's format category (Cf): invisible characters that
/// join, separate, reorder or tag the text around them.
const fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{600}'..='\u{605}'
            | '\u{61c}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// A client name as it is shown and stored: no control or format characters.
#[must_use]
pub fn display_name(name: &str) -> String {
    name.chars()
        .filter(|&c| !c.is_control() && !is_format(c))
        .take(NAME_MAX)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// A client's home page, kept only when it is a short `https` URL.
#[must_use]
pub fn home_page(uri: Option<&str>) -> Option<String> {
    uri.filter(|uri| {
        uri.len() <= URI_MAX
            && !uri.contains(char::is_control)
            && Url::parse(uri).is_ok_and(|url| url.scheme() == "https")
    })
    .map(str::to_owned)
}

/// Reads the document fetched from `client_id`.
fn parse(client_id: &str, body: &[u8]) -> Result<Client, MetadataError> {
    let document: Value = serde_json::from_slice(body).map_err(|_error| MetadataError::Document)?;
    let text = |key: &str| document.get(key).and_then(Value::as_str);
    let listed = document
        .get("redirect_uris")
        .and_then(Value::as_array)
        .filter(|uris| uris.len() <= REDIRECTS_MAX)
        .ok_or(MetadataError::Document)?;
    let redirect_uris: Vec<String> = listed
        .iter()
        .filter_map(Value::as_str)
        .filter(|uri| redirect::is_acceptable(uri))
        .map(str::to_owned)
        .collect();
    let name = display_name(text("client_name").unwrap_or_default());
    let public = document
        .get("token_endpoint_auth_method")
        .is_none_or(|method| method == "none")
        && document.get("client_secret").is_none();
    if text("client_id") != Some(client_id)
        || name.is_empty()
        || redirect_uris.is_empty()
        || !public
    {
        return Err(MetadataError::Document);
    }
    Ok(Client {
        client_id: client_id.to_owned(),
        name,
        uri: home_page(text("client_uri")),
        redirect_uris,
    })
}

//! What MCP sign-in does with outside URLs: redirect URIs and the fetch of a
//! client's metadata document.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a test fails loudly when a fixture or an answer is not what it should be"
)]

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, FixedOffset};
use flakeradar::BoxFuture;
use flakeradar::oauth::address::is_public;
use flakeradar::oauth::metadata::{
    DOCUMENT_MAX, FETCHES, Fetched, HttpTransport, MetadataClient, MetadataError, Resolve,
    SystemResolve, Transport, display_name, home_page,
};
use flakeradar::oauth::redirect;
use reqwest::Url;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ID: &str = "https://client.example/client.json";
const PUBLIC: &str = "93.184.216.34";

fn now() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-07-21T12:00:00+00:00").expect("an instant")
}

fn ip(text: &str) -> IpAddr {
    text.parse().expect("an address")
}

/// Answers one set of addresses per lookup, the last one for ever after.
#[derive(Debug)]
struct Names(Mutex<Vec<Vec<IpAddr>>>, Mutex<usize>);

impl Names {
    fn new(answers: &[&[&str]]) -> Arc<Self> {
        let answers = answers
            .iter()
            .map(|addresses| addresses.iter().copied().map(ip).collect())
            .collect();
        Arc::new(Self(Mutex::new(answers), Mutex::new(0)))
    }

    fn lookups(&self) -> usize {
        *self.1.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Resolve for Names {
    fn resolve<'a>(&'a self, _host: &'a str, _port: u16) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        *self.1.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let mut answers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let answer = if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers.first().cloned().unwrap_or_default()
        };
        Box::pin(async move { Ok(answer) })
    }
}

/// Answers one response and records where each request went.
#[derive(Debug)]
struct Server {
    answer: Option<Fetched>,
    asked: Mutex<Vec<SocketAddr>>,
}

impl Server {
    fn answering(status: u16, body: impl Into<Vec<u8>>) -> Arc<Self> {
        Arc::new(Self {
            answer: Some(Fetched {
                status,
                cache_control: None,
                body: body.into(),
            }),
            asked: Mutex::default(),
        })
    }

    /// Never answers.
    fn silent() -> Arc<Self> {
        Arc::new(Self {
            answer: None,
            asked: Mutex::default(),
        })
    }

    fn asked(&self) -> Vec<SocketAddr> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Transport for Server {
    fn get<'a>(
        &'a self,
        _url: &'a Url,
        address: SocketAddr,
    ) -> BoxFuture<'a, Result<Fetched, MetadataError>> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(address);
        match self.answer.clone() {
            Some(answer) => Box::pin(async move { Ok(answer) }),
            None => Box::pin(std::future::pending()),
        }
    }
}

fn document(changes: &Value) -> Vec<u8> {
    let mut document = json!({
        "client_id": ID,
        "client_name": "Example",
        "redirect_uris": ["http://127.0.0.1/callback"],
    });
    for (key, value) in changes.as_object().expect("an object") {
        document[key] = value.clone();
    }
    document.to_string().into_bytes()
}

async fn fetch(
    names: &Arc<Names>,
    server: &Arc<Server>,
    client_id: &str,
) -> Result<String, MetadataError> {
    let resolver: Arc<dyn Resolve> = Arc::<Names>::clone(names);
    let transport: Arc<dyn Transport> = Arc::<Server>::clone(server);
    MetadataClient::new(resolver, transport)
        .client(client_id, now())
        .await
        .map(|client| client.name)
}

#[test]
fn only_public_unicast_addresses_pass() {
    for refused in [
        "0.0.0.0",
        "10.1.2.3",
        "100.64.0.1",
        "100.127.255.255",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.8",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:127.0.0.1",
        "::ffff:93.184.216.34",
        "64:ff9b::a00:1",
        "64:ff9b:1::1",
        "100::1",
        "2001::1",
        "2001:db8::1",
        "2002:0a00:0001::1",
        "3fff::1",
        "fc00::1",
        "fd00:ec2::254",
        "fe80::1",
        "ff02::1",
    ] {
        assert!(!is_public(ip(refused)), "{refused}");
    }
    for public in [
        PUBLIC,
        "8.8.8.8",
        "100.128.0.1",
        "172.32.0.1",
        "2606:4700::1111",
    ] {
        assert!(is_public(ip(public)), "{public}");
    }
}

#[tokio::test]
async fn a_name_with_any_private_address_is_never_connected_to() {
    for addresses in [
        &["127.0.0.1"][..],
        &[PUBLIC, "10.0.0.1"],
        &["::ffff:10.0.0.1"],
        &[],
    ] {
        let names = Names::new(&[addresses]);
        let server = Server::answering(200, document(&json!({})));
        assert_eq!(
            fetch(&names, &server, ID).await,
            Err(MetadataError::Address),
            "{addresses:?}"
        );
        assert_eq!(server.asked(), [] as [SocketAddr; 0]);
    }
    for literal in [
        "https://127.0.0.1/client.json",
        "https://[::1]/client.json",
        "https://169.254.169.254/latest/meta-data",
        "https://2130706433/client.json",
    ] {
        let server = Server::answering(200, document(&json!({})));
        let answer = fetch(&Names::new(&[&[PUBLIC]]), &server, literal).await;
        assert!(answer.is_err(), "{literal}");
        assert_eq!(server.asked(), [] as [SocketAddr; 0], "{literal}");
    }
}

#[tokio::test]
async fn the_connection_goes_to_the_address_that_was_checked() {
    // A rebinding name answers a public address first and loopback after.
    let names = Names::new(&[&[PUBLIC], &["127.0.0.1"]]);
    let server = Server::answering(200, document(&json!({})));
    assert_eq!(fetch(&names, &server, ID).await, Ok("Example".to_owned()));
    assert_eq!(names.lookups(), 1);
    assert_eq!(server.asked(), [SocketAddr::new(ip(PUBLIC), 443)]);
}

#[tokio::test]
async fn only_an_exact_https_url_with_a_path_is_looked_up() {
    let long = format!("https://client.example/{}", "a".repeat(512));
    for client_id in [
        "http://client.example/client.json",
        "https://client.example",
        "https://client.example/",
        "https://user@client.example/client.json",
        "https://:pass@client.example/client.json",
        "https://client.example/a/../client.json",
        "https://client.example/client.json#x",
        "https://CLIENT.example/client.json",
        "https://client.example./client.json",
        &long,
    ] {
        let names = Names::new(&[&[PUBLIC]]);
        let server = Server::answering(200, document(&json!({})));
        assert_eq!(
            fetch(&names, &server, client_id).await,
            Err(MetadataError::Url),
            "{client_id}"
        );
        assert_eq!(names.lookups(), 0);
    }
}

#[tokio::test]
async fn a_redirect_a_large_body_or_a_wrong_document_gives_no_client() {
    let names = Names::new(&[&[PUBLIC]]);
    let cases = [
        (302, Vec::new(), MetadataError::Status),
        (404, document(&json!({})), MetadataError::Status),
        (200, vec![b' '; DOCUMENT_MAX + 1], MetadataError::TooLarge),
        (200, b"<html>".to_vec(), MetadataError::Document),
    ];
    for (status, body, expected) in cases {
        let server = Server::answering(status, body);
        assert_eq!(fetch(&names, &server, ID).await, Err(expected));
    }
    for changes in [
        json!({"client_id": "https://client.example/other.json"}),
        json!({"client_name": ""}),
        json!({"redirect_uris": []}),
        json!({"redirect_uris": ["javascript:alert(1)"]}),
        json!({"redirect_uris": "http://127.0.0.1/callback"}),
        json!({"token_endpoint_auth_method": "private_key_jwt"}),
        json!({"client_secret": "s"}),
    ] {
        let server = Server::answering(200, document(&changes));
        assert_eq!(
            fetch(&names, &server, ID).await,
            Err(MetadataError::Document),
            "{changes}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_host_is_given_up_on_after_five_seconds() {
    let names = Names::new(&[&[PUBLIC]]);
    let before = tokio::time::Instant::now();
    assert_eq!(
        fetch(&names, &Server::silent(), ID).await,
        Err(MetadataError::Timeout)
    );
    assert_eq!(before.elapsed(), std::time::Duration::from_secs(5));
}

/// Fetches `route` of the stub through a name that does not exist, so only the
/// given address can have carried the request.
async fn get_pinned(stub: &MockServer, route: &str) -> Result<Fetched, MetadataError> {
    let address = *stub.address();
    let url =
        Url::parse(&format!("http://pinned.invalid:{}{route}", address.port())).expect("a URL");
    HttpTransport.get(&url, address).await
}

#[tokio::test]
async fn the_http_transport_pins_the_address_follows_nothing_and_stops_at_the_limit() {
    let stub = MockServer::start().await;
    let answers = [
        ("/ok", ResponseTemplate::new(200).set_body_string("{}")),
        (
            "/moved",
            ResponseTemplate::new(302).insert_header("location", "/ok"),
        ),
        (
            "/large",
            ResponseTemplate::new(200).set_body_bytes(vec![b'a'; DOCUMENT_MAX + 1]),
        ),
    ];
    for (route, answer) in answers {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(answer)
            .mount(&stub)
            .await;
    }
    let ok = get_pinned(&stub, "/ok").await.expect("an answer");
    assert_eq!((ok.status, ok.body.as_slice()), (200, b"{}".as_slice()));
    let moved = get_pinned(&stub, "/moved").await.expect("an answer");
    assert_eq!(moved.status, 302);
    assert_eq!(
        get_pinned(&stub, "/large")
            .await
            .map(|fetched| fetched.status),
        Err(MetadataError::TooLarge)
    );
    let asked = stub.received_requests().await.unwrap_or_default();
    assert_eq!(asked.len(), 3, "the redirect was not followed");
}

#[test]
fn redirect_uris_are_limited_to_safe_schemes() {
    for accepted in [
        "https://vscode.dev/redirect",
        "http://localhost:3000/callback",
        "http://127.0.0.1/callback",
        "http://[::1]:5/callback",
        "cursor://anysphere.cursor-mcp/oauth/callback",
        "com.example.app:/callback",
    ] {
        assert!(redirect::is_acceptable(accepted), "{accepted}");
    }
    for refused in [
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "data:text/html,x",
        "file:///etc/passwd",
        "blob:https://a.example/x",
        "vbscript:x",
        "http://attacker.example/cb",
        "http://127.0.0.1.attacker.example/cb",
        "https://user:pass@a.example/cb",
        "https://:pass@a.example/cb",
        "https://a.example/cb#x",
        "myapp://callback",
        "cursor:callback",
        "/relative",
    ] {
        assert!(!redirect::is_acceptable(refused), "{refused}");
    }
}

#[test]
fn only_the_loopback_port_may_differ() {
    let same = [
        ("http://127.0.0.1:1/cb", "http://127.0.0.1:65000/cb"),
        ("http://localhost/cb", "http://localhost:8080/cb"),
        ("http://[::1]:1/cb", "http://[::1]:2/cb"),
        ("https://a.example/cb", "https://a.example/cb"),
    ];
    for (registered, asked) in same {
        assert!(redirect::matches(registered, asked), "{registered} {asked}");
    }
    let different = [
        ("http://127.0.0.1:1/cb", "http://localhost:1/cb"),
        ("http://127.0.0.1/cb", "http://127.0.0.1/cb/"),
        ("http://127.0.0.1/cb", "http://127.0.0.1/cb?a=1"),
        ("https://a.example/cb", "https://a.example:444/cb"),
        ("https://localhost:1/cb", "https://localhost:2/cb"),
        ("https://a.example/cb", "https://a.example/cb2"),
    ];
    for (registered, asked) in different {
        assert!(
            !redirect::matches(registered, asked),
            "{registered} {asked}"
        );
    }
}

#[test]
fn a_display_name_keeps_no_format_characters() {
    let hidden = "\u{ad}\u{600}\u{61c}\u{6dd}\u{70f}\u{890}\u{8e2}\u{180e}\u{200b}\u{200f}\u{202e}\u{2060}\
                  \u{2064}\u{2066}\u{206f}\u{feff}\u{fff9}\u{110bd}\u{110cd}\u{13430}\u{1bca0}\u{1d173}\
                  \u{e0001}\u{e0041}\u{e007f}";
    assert_eq!(display_name(&format!("Cla{hidden}ude Code")), "Claude Code");
    assert_eq!(display_name("Zoë 編集 ✨"), "Zoë 編集 ✨");
}

#[test]
fn a_home_page_is_a_short_https_url() {
    let long = format!("https://a.example/{}", "a".repeat(2048));
    assert_eq!(
        home_page(Some("https://a.example/")),
        Some("https://a.example/".to_owned())
    );
    for refused in [
        &long,
        "https://a.example/\n",
        "http://a.example/",
        "nonsense",
    ] {
        assert_eq!(home_page(Some(refused)), None, "{refused}");
    }
    assert_eq!(display_name("Cla\u{7}ude"), "Claude");
    assert_eq!(redirect::display_host("not a uri"), "");
}

/// Answers every request with one `Cache-Control`, or never connects.
#[derive(Debug)]
struct Caching {
    cache_control: Option<&'static str>,
    reachable: bool,
    fetches: Mutex<usize>,
}

impl Transport for Caching {
    fn get<'a>(
        &'a self,
        url: &'a Url,
        _address: SocketAddr,
    ) -> BoxFuture<'a, Result<Fetched, MetadataError>> {
        *self.fetches.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let answer = if self.reachable {
            Ok(Fetched {
                status: 200,
                cache_control: self.cache_control.map(str::to_owned),
                body: document(&json!({"client_id": url.as_str()})),
            })
        } else {
            Err(MetadataError::Unreachable)
        };
        Box::pin(async move { answer })
    }
}

fn caching(cache_control: Option<&'static str>, reachable: bool) -> Arc<Caching> {
    Arc::new(Caching {
        cache_control,
        reachable,
        fetches: Mutex::default(),
    })
}

fn client_over(server: &Arc<Caching>, names: &Arc<Names>) -> MetadataClient {
    let transport: Arc<dyn Transport> = Arc::<Caching>::clone(server);
    let resolver: Arc<dyn Resolve> = Arc::<Names>::clone(names);
    MetadataClient::new(resolver, transport)
}

#[tokio::test]
async fn a_document_is_remembered_only_as_long_as_it_allows() {
    let later = |seconds| now() + chrono::Duration::seconds(seconds);
    for (cache_control, remembered_for) in [
        (Some("no-store"), 0),
        (Some("private, No-Cache"), 0),
        (Some("max-age=nonsense"), 0),
        (Some("public, max-age=60"), 60),
        (Some("max-age=86400"), 300),
        (None, 300),
    ] {
        let server = caching(cache_control, true);
        let client = client_over(&server, &Names::new(&[&[PUBLIC]]));
        let _ = client.client(ID, now()).await.expect("a client");
        let kept = client.remembered_name(ID, later(remembered_for - 1));
        assert_eq!(
            kept.as_deref(),
            (remembered_for > 0).then_some("Example"),
            "{cache_control:?}"
        );
        assert_eq!(client.remembered_name(ID, later(remembered_for)), None);
        let _ = client
            .client(ID, later((remembered_for - 1).max(0)))
            .await
            .expect("a client");
        let _ = client
            .client(ID, later(remembered_for))
            .await
            .expect("a client");
        let fetches = *server
            .fetches
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert_eq!(
            fetches,
            if remembered_for > 0 { 2 } else { 3 },
            "{cache_control:?}"
        );
    }
}

#[tokio::test]
async fn a_full_memory_of_documents_is_forgotten_at_once() {
    let server = caching(None, true);
    let client = client_over(&server, &Names::new(&[&[PUBLIC]]));
    let id = |n| format!("https://client.example/{n}.json");
    for n in 0..=256 {
        let _ = client.client(&id(n), now()).await.expect("a client");
    }
    assert_eq!(client.remembered_name(&id(0), now()), None);
    assert!(client.remembered_name(&id(256), now()).is_some());
    assert!(format!("{client:?}").starts_with("MetadataClient"));
}

#[tokio::test]
async fn a_host_that_cannot_be_looked_up_or_reached_is_unreachable() {
    #[derive(Debug)]
    struct NoName;
    impl Resolve for NoName {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> BoxFuture<'a, io::Result<Vec<IpAddr>>> {
            Box::pin(async { Err(io::Error::other("no such name")) })
        }
    }
    let server = caching(None, false);
    let transport: Arc<dyn Transport> = Arc::<Caching>::clone(&server);
    let unnamed = MetadataClient::new(Arc::new(NoName), transport);
    assert_eq!(
        unnamed.client(ID, now()).await.map(|client| client.name),
        Err(MetadataError::Unreachable)
    );

    let both = Names::new(&[&["2606:4700::1111", PUBLIC]]);
    assert_eq!(
        client_over(&server, &both)
            .client(ID, now())
            .await
            .map(|client| client.name),
        Err(MetadataError::Unreachable)
    );
    let fetches = *server
        .fetches
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    assert_eq!(fetches, 2, "every address is tried");
}

#[tokio::test]
async fn the_system_resolver_finds_the_local_host() {
    let found = SystemResolve
        .resolve("localhost", 443)
        .await
        .expect("localhost resolves");
    assert_ne!(found, [] as [IpAddr; 0]);
    assert!(found.iter().all(IpAddr::is_loopback), "{found:?}");
}

#[tokio::test]
async fn the_http_transport_reports_a_dead_host_an_endless_body_and_the_cache_header() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let dead = closed.local_addr().expect("an address");
    drop(closed);
    let url = Url::parse("http://pinned.invalid/x").expect("a URL");
    let status = |answer: Result<Fetched, MetadataError>| answer.map(|fetched| fetched.status);
    assert_eq!(
        status(HttpTransport.get(&url, dead).await),
        Err(MetadataError::Unreachable)
    );
    let hostless = Url::parse("data:text/plain,x").expect("a URL");
    assert_eq!(
        status(HttpTransport.get(&hostless, dead).await),
        Err(MetadataError::Url)
    );

    // No Content-Length: the limit has to hold while the body arrives.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let endless = listener.local_addr().expect("an address");
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (mut stream, _) = listener.accept().await.expect("a connection");
        let _ = stream.read(&mut [0; 1024]).await;
        let head = b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n";
        let _ = stream.write_all(head).await;
        let _ = stream.write_all(&vec![b'a'; DOCUMENT_MAX + 1]).await;
        let _ = stream.shutdown().await;
    });
    assert_eq!(
        status(HttpTransport.get(&url, endless).await),
        Err(MetadataError::TooLarge)
    );
    server.await.expect("the server ends");

    let stub = MockServer::start().await;
    let answer = ResponseTemplate::new(200).insert_header("cache-control", "max-age=7");
    Mock::given(method("GET"))
        .respond_with(answer)
        .mount(&stub)
        .await;
    let fetched = get_pinned(&stub, "/x").await.expect("an answer");
    assert_eq!(fetched.cache_control.as_deref(), Some("max-age=7"));
}

#[tokio::test(start_paused = true)]
async fn many_requests_at_once_start_only_a_few_fetches() {
    let names = Names::new(&vec![&[PUBLIC][..]; 100]);
    let server = Server::silent();
    let resolver: Arc<dyn Resolve> = names;
    let transport: Arc<dyn Transport> = Arc::<Server>::clone(&server) as _;
    let client = Arc::new(MetadataClient::new(resolver, transport));
    let mut fetches = tokio::task::JoinSet::new();
    for n in 0..100 {
        let client = Arc::clone(&client);
        let _ = fetches.spawn(async move {
            let now = DateTime::UNIX_EPOCH.fixed_offset();
            client.client(&format!("{ID}{n}"), now).await.map(|_| ())
        });
    }
    let mut busy = 0;
    while let Some(answer) = fetches.join_next().await {
        busy += usize::from(answer.expect("the fetch runs") == Err(MetadataError::Busy));
    }
    assert_eq!(server.asked().len(), FETCHES);
    assert_eq!(busy, 100 - FETCHES);
}

#[tokio::test]
async fn only_port_443_is_fetched_from() {
    let names = Names::new(&vec![&[PUBLIC][..]; 100]);
    let server = Server::answering(200, document(&json!({})));
    let answer = fetch(&names, &server, "https://client.example:8443/client.json").await;
    assert_eq!(answer, Err(MetadataError::Url));
    assert_eq!(server.asked(), Vec::<SocketAddr>::new());
}

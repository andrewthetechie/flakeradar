//! Finds a PostgreSQL server for the test suite.
//!
//! Nextest runs every test in its own process, so a per-process container would
//! start hundreds of containers. Instead one container is reused under a name
//! every process agrees on, guarded by a file lock so two processes do not try
//! to create it at the same time. `FLAKERADAR_TEST_DATABASE_URL` skips Docker
//! entirely, which is how a build with only a plain PostgreSQL server runs.

// Rust guideline compliant 2026-07-21

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpStream};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::error::TestError;

/// Name of the container every test process reuses.
const CONTAINER: &str = "flakeradar-test-postgres";

/// Container image built from the supported PostgreSQL major.
///
/// The major is stated once in `.github/postgres-version` and read at compile
/// time by this crate's build script.
const IMAGE: &str = concat!("postgres:", env!("FLAKERADAR_POSTGRES_MAJOR"), "-alpine");

/// Role, password and database the reused container is created with.
const USER: &str = "flakeradar";
/// Password for [`USER`]; the container listens on loopback only.
const PASSWORD: &str = "flakeradar";
/// Database [`USER`] owns; tests create their own databases beside it.
const DATABASE: &str = "flakeradar";

/// How long a newly started container may take to accept connections.
///
/// PostgreSQL initializes its data directory on first start, which can take
/// several seconds on a cold cache; the CI service container gets 50 seconds and
/// is normally ready well inside it.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);

/// How long to wait between readiness probes.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// The PostgreSQL server the test suite uses, as a connection URL.
///
/// `FLAKERADAR_TEST_DATABASE_URL` wins when it is set and not blank, so no
/// Docker is needed. Otherwise this returns the URL of one reused container,
/// starting it on first use.
///
/// # Errors
///
/// Returns [`TestError::Docker`] when Docker is missing or the container cannot
/// be started, when it is still not accepting connections when its startup
/// deadline passes, and when the existing container was created from another
/// image, which names the removal command rather than running it.
pub fn ensure_postgres() -> Result<String, TestError> {
    let env_url = std::env::var("FLAKERADAR_TEST_DATABASE_URL");
    if let Some(url) = configured_url(env_url.ok().as_deref()) {
        return Ok(url);
    }
    let _lock = lock()?;
    let port = ensure_container()?;
    Ok(format!(
        "postgresql://{USER}:{PASSWORD}@127.0.0.1:{port}/{DATABASE}"
    ))
}

/// The configured database URL when `raw` holds a non-blank value.
fn configured_url(raw: Option<&str>) -> Option<String> {
    raw.filter(|url| !url.trim().is_empty()).map(str::to_owned)
}

/// Rewrites `url` so it names the `database` database on the same server.
///
/// Query parameters are kept, because a hosted server may need them.
///
/// # Errors
///
/// Returns [`TestError::Fixture`] when `url` has no scheme.
pub(crate) fn with_database(url: &str, database: &str) -> Result<String, TestError> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| TestError::Fixture(format!("{url} is not a URL")))?;
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let query = tail
        .split_once('?')
        .map_or_else(String::new, |(_, query)| format!("?{query}"));
    Ok(format!("{scheme}://{authority}/{database}{query}"))
}

/// Takes the cross-process lock that guards container creation.
fn lock() -> Result<File, TestError> {
    let path = std::env::temp_dir().join("flakeradar-test-postgres.lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| TestError::Docker(format!("cannot open {}: {error}", path.display())))?;
    file.lock()
        .map_err(|error| TestError::Docker(format!("cannot lock {}: {error}", path.display())))?;
    Ok(file)
}

/// Ensures the reused container runs, and returns its host port.
///
/// A container left over from another supported major is reported rather than
/// recreated, because it may hold databases under debugging.
fn ensure_container() -> Result<u16, TestError> {
    ensure_container_with(&run_docker)
}

/// Ensures the reused container runs through `docker`, and returns its host port.
fn ensure_container_with(
    docker: &impl Fn(&[&str]) -> Result<String, TestError>,
) -> Result<u16, TestError> {
    match container_status(docker) {
        Some(status) => {
            if let Some(message) = container_image(docker).as_deref().and_then(stale_container) {
                return Err(TestError::Docker(message));
            }
            if status != "running" {
                docker(&["start", CONTAINER])?;
            }
        }
        None => {
            docker(&[
                "run",
                "--detach",
                "--name",
                CONTAINER,
                "--env",
                &format!("POSTGRES_USER={USER}"),
                "--env",
                &format!("POSTGRES_PASSWORD={PASSWORD}"),
                "--env",
                &format!("POSTGRES_DB={DATABASE}"),
                "--publish",
                "127.0.0.1::5432",
                IMAGE,
            ])?;
        }
    }
    let port = host_port(docker)?;
    wait_until_ready(port)?;
    Ok(port)
}

/// The container's state, or `None` when Docker has no such container.
fn container_status(docker: &impl Fn(&[&str]) -> Result<String, TestError>) -> Option<String> {
    docker(&["inspect", "--format", "{{.State.Status}}", CONTAINER])
        .ok()
        .filter(|status| !status.is_empty())
}

/// The image Docker reports for the reused container, if it reports one.
fn container_image(docker: &impl Fn(&[&str]) -> Result<String, TestError>) -> Option<String> {
    let output = docker(&["inspect", "--format", "{{.Config.Image}}", CONTAINER]).ok()?;
    nonempty_image(&output)
}

/// The image reference from Docker's inspect output, if it is not blank.
fn nonempty_image(output: &str) -> Option<String> {
    (!output.is_empty()).then(|| output.to_owned())
}

/// Why the reused container holds another image, or `None` when it holds `IMAGE`.
///
/// A stale container is reported instead of recreated: it may hold databases the
/// developer was debugging, which a recreation would silently drop.
fn stale_container(found: &str) -> Option<String> {
    (found != IMAGE).then(|| {
        format!(
            "{CONTAINER} runs image {found:?}, but this suite needs {IMAGE:?}. It is left in \
             place because it may hold databases under debugging; remove it with `docker rm -f \
             {CONTAINER}` and rerun the suite to start a container on the wanted image."
        )
    })
}

/// The host port Docker published for the container's 5432.
fn host_port(docker: &impl Fn(&[&str]) -> Result<String, TestError>) -> Result<u16, TestError> {
    let output = docker(&["port", CONTAINER, "5432/tcp"])?;
    let port = output
        .lines()
        .next()
        .and_then(|line| line.rsplit(':').next())
        .and_then(|port| port.trim().parse().ok())
        .ok_or_else(|| TestError::Docker(format!("no published port in {output:?}")))?;
    Ok(port)
}

/// Probes the published port until a PostgreSQL server answers on it.
///
/// `pg_isready` inside the container answers over the unix socket, which the
/// temporary server the image starts while it runs `initdb` answers too, so it
/// can report ready before the container serves the port every test connects to.
/// This sends the first bytes of a real connection instead.
fn wait_until_ready(port: u16) -> Result<(), TestError> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    while Instant::now() < deadline {
        if answers_a_connection(port) {
            return Ok(());
        }
        std::thread::sleep(READY_POLL_INTERVAL);
    }
    Err(TestError::Docker(format!(
        "{CONTAINER} did not accept connections within {STARTUP_TIMEOUT:?}"
    )))
}

/// Whether a PostgreSQL server answers an `SSLRequest` on `port`.
///
/// The message is the one every client sends first: a four-byte length and the
/// code `80877103`. A server that is accepting connections answers `S` or `N`;
/// anything else, including a closed socket, means it is not.
fn answers_a_connection(port: u16) -> bool {
    /// A PostgreSQL `SSLRequest`: length 8, then the code 80877103.
    const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];

    let Ok(mut stream) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) else {
        return false;
    };
    if stream.set_read_timeout(Some(READY_POLL_INTERVAL)).is_err() {
        return false;
    }
    if stream.write_all(&SSL_REQUEST).is_err() {
        return false;
    }
    let mut answer = [0_u8; 1];
    stream.read_exact(&mut answer).is_ok() && (answer[0] == b'S' || answer[0] == b'N')
}

/// Runs `docker` with `args`, returning its trimmed standard output.
fn run_docker(args: &[&str]) -> Result<String, TestError> {
    let output = Command::new("docker")
        .args(args)
        .output()
        .map_err(|error| {
            TestError::Docker(format!("cannot run docker {}: {error}", args.join(" ")))
        })?;
    if !output.status.success() {
        return Err(TestError::Docker(format!(
            "docker {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    //! The helpers that need no server: URL rewriting, the lock, the readiness
    //! probe, and the answers Docker gives when it cannot help.

    use std::cell::RefCell;
    use std::fs;
    use std::net::{Ipv4Addr, TcpListener};
    use std::path::Path;
    use std::thread;

    use super::{
        CONTAINER, IMAGE, READY_POLL_INTERVAL, answers_a_connection, configured_url,
        container_status, ensure_container_with, lock, nonempty_image, run_docker, stale_container,
        wait_until_ready, with_database,
    };
    use crate::error::TestError;

    /// Reads the trimmed major from `.github/postgres-version`.
    fn stated_version() -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/postgres-version");
        fs::read_to_string(path)
            .expect(".github/postgres-version exists, as the build script requires")
            .trim()
            .to_owned()
    }

    fn stated_major() -> u32 {
        stated_version()
            .parse()
            .expect("a bare major, as the build script requires")
    }

    /// The image the suite runs on is the major `.github/postgres-version` states,
    /// not one this module remembers: the two must agree or CI certifies a
    /// different database than a local `cargo nextest` exercises.
    #[test]
    fn image_matches_stated_major() {
        assert_eq!(IMAGE, format!("postgres:{}-alpine", stated_version()));
    }

    /// The build script trims the file, so a stray newline or space must not have
    /// reached the image: Docker rejects a reference holding whitespace, and it
    /// would fail every test with a server at an unusable address.
    #[test]
    fn image_has_no_whitespace() {
        assert!(!IMAGE.chars().any(char::is_whitespace), "{IMAGE:?}");
    }

    #[test]
    fn replaces_the_database_and_keeps_the_query() {
        assert_eq!(
            with_database(
                "postgresql://flakeradar:flakeradar@localhost:5432/flakeradar?sslmode=disable",
                "postgres"
            )
            .ok(),
            Some(
                "postgresql://flakeradar:flakeradar@localhost:5432/postgres?sslmode=disable"
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_port_nothing_listens_on_is_not_ready() {
        // Port 1 needs a privileged bind, so no test process can be serving it.
        assert!(!answers_a_connection(1));
    }

    #[test]
    fn refuses_a_url_without_a_scheme() {
        let outcome = with_database("localhost:5432/flakeradar", "postgres");
        assert_eq!(
            outcome
                .expect_err("a URL without a scheme is refused")
                .to_string(),
            "fixture: localhost:5432/flakeradar is not a URL"
        );
    }

    #[test]
    fn the_cross_process_lock_opens_and_locks() {
        let held = lock().expect("the lock file opens and locks");
        assert!(held.metadata().is_ok(), "the lock file exists");
    }

    #[test]
    fn docker_with_no_such_container_answers_no_status() {
        // Whether Docker is missing entirely or only knows nothing of the
        // container, the state is None; whatever it answers, it is not blank.
        let status = container_status(&run_docker);
        assert!(
            status.as_ref().is_none_or(|answer| !answer.is_empty()),
            "{status:?}"
        );
    }

    #[test]
    fn a_docker_command_that_cannot_run_is_an_error() {
        let outcome = run_docker(&["--definitely-not-a-flag"]);
        assert!(outcome.is_err(), "{outcome:?}");
    }

    /// A container held over from the previous major is a developer's data, not a
    /// container to recycle: the failure must say what to remove and why it stayed.
    #[test]
    fn stale_container_names_images_and_removal() {
        let stale = format!("postgres:{}-alpine", stated_major() - 1);
        let outcome = stale_container(&stale);
        let message = outcome.expect("a container on the previous major is stale");
        for expected in [
            CONTAINER,
            stale.as_str(),
            IMAGE,
            "docker rm -f flakeradar-test-postgres",
            "left in place",
        ] {
            assert!(message.contains(expected), "{message:?} lacks {expected:?}");
        }
    }

    #[test]
    fn current_image_is_not_stale() {
        assert!(stale_container(IMAGE).is_none(), "{IMAGE:?}");
    }

    /// Blank inspect output means no image, while a reference is kept as reported.
    #[test]
    fn blank_image_output_is_none() {
        let current = format!("postgres:{}-alpine", stated_major());
        assert_eq!(nonempty_image(""), None);
        assert_eq!(nonempty_image(&current), Some(current));
    }

    /// Binds a loopback port that answers every readiness probe with `answer`.
    fn greeter(answer: u8) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback port binds");
        let port = listener
            .local_addr()
            .expect("a bound port has an address")
            .port();
        thread::spawn(move || {
            let mut request = [0_u8; 8];
            while let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read as _, Write as _};
                let _ = stream.read_exact(&mut request);
                let _ = stream.write_all(&[answer]);
            }
        });
        port
    }

    /// A Docker runner that answers `status` and `image` for inspect calls, records
    /// every call, and returns `port_output` for the published-port query.
    fn fake_docker<'a>(
        status: Option<&'a str>,
        image: &'a str,
        port_output: &'a str,
        calls: &'a RefCell<Vec<Vec<String>>>,
    ) -> impl Fn(&[&str]) -> Result<String, TestError> + 'a {
        move |args: &[&str]| {
            calls
                .borrow_mut()
                .push(args.iter().map(|arg| (*arg).to_owned()).collect());
            match args {
                ["inspect", "--format", "{{.State.Status}}", _] => status
                    .map(str::to_owned)
                    .ok_or_else(|| TestError::Docker("no such container".to_owned())),
                ["inspect", "--format", "{{.Config.Image}}", _] => Ok(image.to_owned()),
                ["port", _, "5432/tcp"] => Ok(port_output.to_owned()),
                _ => Ok(String::new()),
            }
        }
    }

    fn commands(calls: &RefCell<Vec<Vec<String>>>) -> Vec<String> {
        calls.borrow().iter().map(|call| call[0].clone()).collect()
    }

    #[test]
    fn ensure_container_refuses_a_stale_container_without_recreating_it() {
        let stale = format!("postgres:{}-alpine", stated_major() - 1);
        for status in ["running", "exited"] {
            let calls = RefCell::new(Vec::new());
            let docker = fake_docker(Some(status), &stale, "127.0.0.1:1", &calls);
            let outcome = ensure_container_with(&docker);
            let message = outcome
                .expect_err("a stale container must fail")
                .to_string();
            assert!(message.contains("docker rm -f flakeradar-test-postgres"));
            let ran = commands(&calls);
            assert!(!ran.contains(&"run".to_owned()), "{ran:?}");
            assert!(!ran.contains(&"start".to_owned()), "{ran:?}");
        }
    }

    #[test]
    fn ensure_container_starts_a_stopped_current_container() {
        let port = greeter(b'N');
        let calls = RefCell::new(Vec::new());
        let port_output = format!("127.0.0.1:{port}");
        let docker = fake_docker(Some("exited"), IMAGE, &port_output, &calls);
        assert_eq!(ensure_container_with(&docker).ok(), Some(port));
        assert!(commands(&calls).contains(&"start".to_owned()));
    }

    #[test]
    fn ensure_container_creates_a_missing_container_on_the_stated_image() {
        let port = greeter(b'N');
        let calls = RefCell::new(Vec::new());
        let port_output = format!("127.0.0.1:{port}");
        let docker = fake_docker(None, "", &port_output, &calls);
        assert_eq!(ensure_container_with(&docker).ok(), Some(port));
        let recorded = calls.borrow();
        let run = recorded
            .iter()
            .find(|call| call[0] == "run")
            .expect("a run call");
        assert!(run.contains(&IMAGE.to_owned()), "{run:?}");
    }

    #[test]
    fn ensure_container_accepts_a_running_container_with_no_reported_image() {
        let port = greeter(b'N');
        let calls = RefCell::new(Vec::new());
        let port_output = format!("127.0.0.1:{port}");
        let docker = fake_docker(Some("running"), "", &port_output, &calls);
        assert_eq!(ensure_container_with(&docker).ok(), Some(port));
        let ran = commands(&calls);
        assert!(!ran.contains(&"run".to_owned()), "{ran:?}");
        assert!(!ran.contains(&"start".to_owned()), "{ran:?}");
    }

    #[test]
    fn ensure_container_rejects_port_output_without_a_port() {
        let calls = RefCell::new(Vec::new());
        let docker = fake_docker(Some("running"), IMAGE, "unparseable", &calls);
        let outcome = ensure_container_with(&docker);
        assert!(outcome.is_err(), "{outcome:?}");
    }

    #[test]
    fn configured_url_wins_only_when_non_blank() {
        let url = "postgresql://flakeradar:flakeradar@localhost:5432/flakeradar";
        assert_eq!(configured_url(Some(url)), Some(url.to_owned()));
        assert_eq!(configured_url(Some("  \n")), None);
        assert_eq!(configured_url(None), None);
    }

    #[test]
    fn a_port_that_answers_the_ssl_request_is_ready() {
        let port = greeter(b'N');
        assert!(
            answers_a_connection(port),
            "an N answer is a server that takes connections"
        );
        assert!(
            wait_until_ready(port).is_ok(),
            "the port answers a real connection"
        );
    }

    #[test]
    fn a_server_that_demands_ssl_is_ready_too() {
        let port = greeter(b'S');
        assert!(
            answers_a_connection(port),
            "an S answer is a server that takes connections"
        );
    }

    #[test]
    fn a_server_that_answers_nothing_is_not_ready() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback port binds");
        let port = listener
            .local_addr()
            .expect("a bound port has an address")
            .port();
        // A server that ends the connection instead of answering the probe: a
        // PostgreSQL server still running `initdb`, or nothing behind the port at
        // all. The read has no answer to wait for, so the probe says not ready.
        let _closer = thread::spawn(move || {
            let mut request = [0_u8; 8];
            while let Ok((mut stream, _)) = listener.accept() {
                use std::io::Read as _;
                let _ = stream.read_exact(&mut request);
                drop(stream);
            }
        });

        assert!(
            !answers_a_connection(port),
            "a connection that goes unanswered is not a ready server"
        );
    }

    #[test]
    fn a_port_that_starts_answering_part_way_through_becomes_ready() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback port binds");
        let port = listener
            .local_addr()
            .expect("a bound port has an address")
            .port();
        // The first probe lands while the server has not started answering, which
        // is what the container does while it initializes its data directory; the
        // read times out rather than failing the wait, and a later probe gets its
        // answer. The wait is a multiple of the probe's own read timeout, so the
        // first probe cannot lose the race to the answer this thread is holding.
        let _slow_greeter = thread::spawn(move || {
            thread::sleep(READY_POLL_INTERVAL * 3);
            let mut request = [0_u8; 8];
            while let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read as _, Write as _};
                let _ = stream.read_exact(&mut request);
                let _ = stream.write_all(b"N");
            }
        });

        assert!(
            wait_until_ready(port).is_ok(),
            "a port that starts answering within the startup timeout is ready"
        );
    }
}

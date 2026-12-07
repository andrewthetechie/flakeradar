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

/// Container image, from the supported major stated once in
/// `.github/postgres-version` and read at compile time by this crate's build script.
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
    if let Ok(url) = std::env::var("FLAKERADAR_TEST_DATABASE_URL")
        && !url.trim().is_empty()
    {
        return Ok(url);
    }
    let _lock = lock()?;
    let port = ensure_container()?;
    Ok(format!(
        "postgresql://{USER}:{PASSWORD}@127.0.0.1:{port}/{DATABASE}"
    ))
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
    match container_status() {
        Some(status) => {
            if let Some(message) = container_image().as_deref().and_then(stale_container) {
                return Err(TestError::Docker(message));
            }
            if status != "running" {
                run_docker(&["start", CONTAINER])?;
            }
        }
        None => {
            run_docker(&[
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
    let port = host_port()?;
    wait_until_ready(port)?;
    Ok(port)
}

/// The container's state, or `None` when Docker has no such container.
fn container_status() -> Option<String> {
    let output = Command::new("docker")
        .args(["inspect", "--format", "{{.State.Status}}", CONTAINER])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The image Docker reports for the reused container, if it reports one.
fn container_image() -> Option<String> {
    let output = Command::new("docker")
        .args(["inspect", "--format", "{{.Config.Image}}", CONTAINER])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|image| !image.is_empty())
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
fn host_port() -> Result<u16, TestError> {
    let output = run_docker(&["port", CONTAINER, "5432/tcp"])?;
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

    use std::fs;
    use std::net::{Ipv4Addr, TcpListener};
    use std::path::Path;
    use std::thread;

    use super::{
        CONTAINER, IMAGE, READY_POLL_INTERVAL, answers_a_connection, container_image,
        container_status, lock, run_docker, stale_container, wait_until_ready, with_database,
    };
    use crate::error::TestError;

    /// The image the suite runs on is the major `.github/postgres-version` states,
    /// not one this module remembers: the two must agree or CI certifies a
    /// different database than a local `cargo nextest` exercises.
    #[test]
    fn the_image_holds_the_stated_supported_major() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/postgres-version");
        let stated = fs::read_to_string(&path)
            .expect(".github/postgres-version exists, as the build script requires");
        assert_eq!(IMAGE, format!("postgres:{}-alpine", stated.trim()));
    }

    /// The build script trims the file, so a stray newline or space must not have
    /// reached the image: Docker rejects a reference holding whitespace, and it
    /// would fail every test with a server at an unusable address.
    #[test]
    fn the_image_holds_no_whitespace() {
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
        assert!(
            matches!(&outcome, Err(TestError::Fixture(message)) if message.contains("is not a URL")),
            "{outcome:?}"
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
        let status = container_status();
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

    /// The major `.github/postgres-version` states, read rather than written here so
    /// a test cannot restate the version the hygiene test guards.
    fn stated_major() -> u32 {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/postgres-version");
        fs::read_to_string(path)
            .expect(".github/postgres-version exists, as the build script requires")
            .trim()
            .parse()
            .expect("a bare major, as the build script requires")
    }

    /// A container held over from the previous major is a developer's data, not a
    /// container to recycle: the failure must say what to remove and why it stayed.
    #[test]
    fn names_both_images_and_the_removal_command_for_a_stale_container() {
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
    fn the_image_this_suite_creates_is_not_stale() {
        assert!(stale_container(IMAGE).is_none(), "{IMAGE:?}");
    }

    /// The check skips a container Docker reports no image for, so the answer is
    /// either a real reference or `None`, never a blank that would read as stale.
    #[test]
    fn docker_with_no_image_to_report_answers_no_image() {
        let image = container_image();
        assert!(
            image.as_ref().is_none_or(|found| !found.is_empty()),
            "{image:?}"
        );
    }

    /// The rule compares against `IMAGE`, which the build script derived from the
    /// version file: a reference built the same way from that file must match it.
    #[test]
    fn the_stated_major_builds_a_matching_reference() {
        let current = format!("postgres:{}-alpine", stated_major());
        assert!(stale_container(&current).is_none(), "{current:?}");
    }

    #[test]
    fn a_port_that_answers_the_ssl_request_is_ready() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback port binds");
        let port = listener
            .local_addr()
            .expect("a bound port has an address")
            .port();
        // A stand-in server that answers every probe with `N`, the answer a
        // PostgreSQL server gives when it does not require SSL.
        let _greeter = thread::spawn(move || {
            let mut request = [0_u8; 8];
            while let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read as _, Write as _};
                let _ = stream.read_exact(&mut request);
                let _ = stream.write_all(b"N");
            }
        });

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
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback port binds");
        let port = listener
            .local_addr()
            .expect("a bound port has an address")
            .port();
        // A server that would switch the connection to TLS answers `S`; it is
        // accepting connections, which is all the readiness probe asks.
        let _greeter = thread::spawn(move || {
            let mut request = [0_u8; 8];
            while let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read as _, Write as _};
                let _ = stream.read_exact(&mut request);
                let _ = stream.write_all(b"S");
            }
        });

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

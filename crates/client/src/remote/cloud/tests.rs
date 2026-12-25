use super::*;
use crate::remote::{Access, Remote};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use substate_protocol::pairing::{EXCHANGE, KEY, TOKEN};

struct Asked {
    route: String,
    headers: Vec<String>,
    body: String,
}

/// Answer one request per reply, in order, and return what was asked.
fn service(replies: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<Vec<Asked>>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", server.local_addr().unwrap());
    let asked = std::thread::spawn(move || {
        let answer = |(status, reply): (u16, String)| {
            let (mut connection, _) = server.accept().unwrap();
            let mut input = BufReader::new(connection.try_clone().unwrap());
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                headers.push(line.trim().to_ascii_lowercase());
            }
            let length = headers
                .iter()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map_or(0, |n| n.parse().unwrap());
            let mut body = vec![0; length];
            input.read_exact(&mut body).unwrap();
            let size = reply.len();
            write!(
                connection,
                "HTTP/1.1 {status} X\r\nContent-Type: application/x-ndjson\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{reply}"
            )
            .unwrap();
            Asked {
                route: headers[0].split(' ').nth(1).unwrap().to_owned(),
                headers,
                body: String::from_utf8(body).unwrap(),
            }
        };
        replies.into_iter().map(answer).collect()
    });
    (origin, asked)
}

fn grant(token: &str) -> (u16, String) {
    let reply = format!(r#"{{"token":"{token}","expires_in":3600,"renewable_for":86400}}"#);
    (200, reply)
}

fn refused() -> (u16, String) {
    (401, String::new())
}

fn transport(origin: &str) -> Transport {
    let mut transport =
        Endpoint::Hosted.connect_through(Some(&Network::default()), Some("setup".into()));
    transport.origin = origin.into();
    transport
}

fn repository() -> RepositoryId {
    RepositoryId("local-one".into())
}

fn claude(run: &str) -> Environment {
    Environment {
        key: None,
        run: Some(run.into()),
        network: Network::default(),
    }
}

fn machine(token: &str, cloud: Option<Run>) -> Machine {
    Machine {
        endpoint: Endpoint::Hosted,
        token: token.into(),
        repository: repository(),
        cloud,
    }
}

/// A home that joined, whose token is due for renewal or not.
fn joined(due: bool) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let run = Run {
        run: "run-1".into(),
        renew_at: if due { 0 } else { u64::MAX },
        network: Network::default(),
    };
    save(home.path(), &machine("first", Some(run))).unwrap();
    home
}

fn remote(home: &Path, origin: &str) -> Remote {
    Remote {
        transport: transport(origin),
        access: Access::Cloud(home.to_owned()),
        repository: Some(repository()),
    }
}

/// Nothing listens there, so a test that asks anything of it fails.
const NOWHERE: &str = "http://127.0.0.1:1";

fn join(home: &Path, environment: &Environment, origin: &str) -> Result<Join, &'static str> {
    join_by(home, &repository(), environment, &transport(origin))
}

fn routes(asked: &[Asked]) -> Vec<&str> {
    asked.iter().map(|one| one.route.as_str()).collect()
}

#[test]
fn a_container_joins_once() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _) = service(vec![grant("first")]);
    let joined = [(); 2].map(|()| join(home.path(), &claude("run-1"), &origin));
    assert_eq!(joined, [Ok(Join::Joined), Ok(Join::Held)]);
}

/// A home that joins now, and what it asked for.
fn joining() -> (tempfile::TempDir, Vec<Asked>) {
    let home = tempfile::tempdir().unwrap();
    let (origin, asked) = service(vec![grant("first")]);
    join(home.path(), &claude("run-1"), &origin).unwrap();
    (home, asked.join().unwrap())
}

#[test]
fn a_container_joins_with_its_key_and_run() {
    let (_home, asked) = joining();
    let [asked] = &asked[..] else {
        panic!("asked more than once")
    };
    let says = |name: &str| asked.headers.iter().any(|header| header.starts_with(name));
    assert_eq!(asked.route, CLOUD);
    assert_eq!(asked.body, r#"{"run":"run-1"}"#);
    assert!(says(&format!("{KEY}: setup")));
    assert!(!says("authorization") && !says(TOKEN));
}

#[test]
fn a_joined_home_is_private_and_holds_its_run_but_no_key() {
    let (home, _) = joining();
    let file = home.path().join(PAIRED);
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(run(home.path()).as_deref(), Some("run-1"));
    assert_eq!(mode & 0o777, 0o600);
    // A saved key would outlive the run in a copied home.
    assert!(!fs::read_to_string(file).unwrap().contains("setup"));
}

#[test]
fn a_new_way_out_moves_the_run_once() {
    let (home, mut moved) = (joined(false), claude("run-1"));
    moved.network.proxy = Some("http://127.0.0.1:3128".into());
    let joined = [(); 2].map(|()| join(home.path(), &moved, NOWHERE));
    assert_eq!(joined, [Ok(Join::Moved), Ok(Join::Held)]);
}

#[test]
fn a_run_joins_no_other_repository() {
    let (home, other) = (joined(false), RepositoryId("local-two".into()));
    let refused = join_by(home.path(), &other, &claude("run-1"), &transport(NOWHERE));
    assert!(refused.is_err());
}

#[test]
fn a_refused_home_is_left_as_it_was() {
    let home = tempfile::tempdir().unwrap();
    let (origin, _) = service(vec![refused()]);
    let joined = join(home.path(), &claude("run-1"), &origin);
    assert_eq!(joined, Ok(Join::Refused));
    assert!(!configured(home.path()).unwrap());
}

#[test]
fn a_paired_home_stays_its_computers() {
    let home = tempfile::tempdir().unwrap();
    save(home.path(), &machine("laptop", None)).unwrap();
    let joined = join(home.path(), &claude("run-1"), NOWHERE);
    assert_eq!(joined, Ok(Join::Paired));
    assert_eq!(run(home.path()), None);
}

#[test]
fn processes_that_find_a_half_spent_token_renew_it_once() {
    let home = joined(true);
    let (origin, asked) = service(vec![grant("second")]);
    let tokens = std::thread::scope(|scope| {
        let token = || remote(home.path(), &origin).token();
        [(); 4]
            .map(|()| scope.spawn(token))
            .map(|process| process.join().unwrap())
    });
    let asked = asked.join().unwrap();
    assert_eq!(tokens, [(); 4].map(|()| Ok("second".to_owned())));
    assert_eq!(routes(&asked), [RENEW]);
    assert!(asked[0].headers.contains(&format!("{TOKEN}: first")));
    assert!(!asked[0].headers.iter().any(|h| h.starts_with(KEY)));
}

#[test]
fn a_refused_token_is_replaced_and_the_request_sent_again() {
    let home = joined(false);
    // The run lapsed while the container slept, so renewing takes the key.
    let (origin, asked) = service(vec![
        refused(),
        refused(),
        grant("second"),
        (200, "[]".into()),
    ]);
    let remote = remote(home.path(), &origin);
    let reply = remote.post::<Vec<u8>>(EXCHANGE, &Renew {});
    let asked = asked.join().unwrap();
    assert_eq!((reply, remote.pairing_denied()), (Ok(vec![]), false));
    assert_eq!(routes(&asked), [EXCHANGE, RENEW, CLOUD, EXCHANGE]);
    assert!(asked[3].headers.contains(&format!("{TOKEN}: second")));
}

#[test]
fn a_half_spent_token_is_good_through_an_outage() {
    let home = joined(true);
    let (origin, _) = service(vec![(503, String::new())]);
    let token = remote(home.path(), &origin).token();
    assert_eq!(token.as_deref(), Ok("first"));
}

#[test]
fn a_refused_key_ends_the_run_and_nothing_more_is_asked() {
    let home = joined(true);
    let (origin, asked) = service(vec![refused(), refused()]);
    let remote = remote(home.path(), &origin);
    let token = remote.token();
    let posted = remote.post::<()>(EXCHANGE, &Renew {});
    assert_eq!((token, posted), (Err(DENIED), Err(DENIED)));
    assert!(remote.pairing_denied());
    assert_eq!(routes(&asked.join().unwrap()), [RENEW, CLOUD]);
}

#[test]
fn a_run_that_lapsed_on_an_open_stream_joins_again() {
    let home = joined(false);
    let (origin, asked) = service(vec![refused(), grant("second")]);
    let remote = remote(home.path(), &origin);
    remote.ended();
    assert_eq!(routes(&asked.join().unwrap()), [RENEW, CLOUD]);
    assert!(!remote.pairing_denied());
    assert_eq!(remote.token().as_deref(), Ok("second"));
}

#[test]
fn a_view_that_ended_with_its_token_can_open_again() {
    use substate_protocol::wire::{Selector, Viewer};
    let home = joined(false);
    let (origin, _) = service(vec![(200, "{\"error\":401}\n".into())]);
    let (sender, receiver) = std::sync::mpsc::channel();
    let viewer = Viewer {
        session: substate_testkit::id("one"),
        selector: Selector::Status("test/login".into()),
    };
    let heard = move |row: Result<_, _>| sender.send(row.err()).is_ok();
    let _stream = remote(home.path(), &origin).watch(viewer, heard).unwrap();
    assert_eq!(receiver.recv().unwrap(), Some("service unavailable"));
}

fn environment(set: &[(&str, &str)]) -> Option<Environment> {
    Environment::from(&|name| {
        set.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).into())
    })
}

const CONTAINER: (&str, &str) = ("CLAUDE_CODE_REMOTE", "true");
const RUN: (&str, &str) = ("CLAUDE_CODE_REMOTE_SESSION_ID", "cse_1");

#[test]
fn only_a_key_or_a_cloud_container_may_join() {
    assert!(environment(&[]).is_none());
    assert!(environment(&[(KEY_VARIABLE, " ")]).is_none());
    assert!(environment(&[("CLAUDE_CODE_REMOTE", "false"), RUN]).is_none());
}

#[test]
fn a_container_joins_by_its_run_and_a_key_by_itself() {
    for (set, key, run) in [
        ([CONTAINER, RUN], None, Some("cse_1")),
        ([(KEY_VARIABLE, "sbk_1\n"), RUN], Some("sbk_1"), None),
    ] {
        let found = environment(&set).unwrap();
        assert_eq!((found.key.as_deref(), found.run.as_deref()), (key, run));
        assert_eq!(found.has_key(), key.is_some());
    }
}

/// Whether a container with these variables goes through a proxy.
fn proxied(set: &[(&str, &str)]) -> bool {
    let found = environment(&[&[CONTAINER], set].concat()).unwrap();
    found.network.proxy().is_some()
}

#[test]
fn a_container_uses_the_proxy_it_is_given_unless_told_to_skip_it() {
    const PROXY: (&str, &str) = ("HTTPS_PROXY", "http://user:pass@127.0.0.1:3128");
    assert!(proxied(&[PROXY]));
    assert!(proxied(&[PROXY, ("NO_PROXY", "localhost,.example.com")]));
    assert!(!proxied(&[PROXY, ("NO_PROXY", "substate.dev")]));
    assert!(!proxied(&[PROXY, ("NO_PROXY", "localhost, *")]));
}

#[test]
fn only_an_https_proxy_that_speaks_http_is_used() {
    assert!(!proxied(&[("HTTP_PROXY", "http://127.0.0.1:3128")]));
    assert!(!proxied(&[("HTTPS_PROXY", "socks5://127.0.0.1:1080")]));
}

#[test]
fn a_file_without_a_certificate_is_no_trust_store() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("ca.pem");
    fs::write(&empty, "nothing").unwrap();
    let set = [CONTAINER, ("SSL_CERT_FILE", empty.to_str().unwrap())];
    let found = environment(&set).unwrap();
    assert_ne!(found.network.roots, Some(empty));
}

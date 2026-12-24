use super::*;
use crate::remote::{Access, Remote};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use substate_protocol::pairing::{EXCHANGE, KEY};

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

/// A home that joined, whose token is due for renewal or not.
fn joined(home: &Path, due: bool) {
    let machine = Machine {
        endpoint: Endpoint::Hosted,
        token: "first".into(),
        repository: repository(),
        cloud: Some(Run {
            run: "run-1".into(),
            renew_at: if due { 0 } else { u64::MAX },
            network: Network::default(),
        }),
    };
    save(home, &machine).unwrap();
}

fn remote(home: &Path, origin: &str) -> Remote {
    Remote {
        transport: transport(origin),
        access: Access::Cloud(home.to_owned()),
        repository: Some(repository()),
    }
}

fn routes(asked: &[Asked]) -> Vec<&str> {
    asked.iter().map(|one| one.route.as_str()).collect()
}

#[test]
fn a_container_joins_once_with_its_key_and_run() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let (origin, asked) = service(vec![grant("first")]);
    let transport = transport(&origin);
    let join = |environment| join_by(home, &repository(), &environment, &transport);
    assert_eq!(join(claude("run-1")), Ok(Join::Joined));
    // Joining again asks for nothing, with or without the run's name.
    assert_eq!(join(claude("run-1")), Ok(Join::Held));
    let asked = asked.join().unwrap();
    assert_eq!(asked[0].route, CLOUD);
    assert_eq!(asked[0].body, r#"{"run":"run-1"}"#);
    assert!(asked[0].headers.contains(&format!("{KEY}: setup")));
    assert!(
        !asked[0]
            .headers
            .iter()
            .any(|h| h.starts_with("authorization"))
    );
    assert_eq!(run(home).as_deref(), Some("run-1"));
    let mode = fs::metadata(home.join(PAIRED))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    // A saved key would outlive the run in a copied home.
    assert!(
        !fs::read_to_string(home.join(PAIRED))
            .unwrap()
            .contains("setup")
    );
}

#[test]
fn a_new_way_out_moves_the_run_and_another_repository_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    joined(home, false);
    let transport = transport("http://127.0.0.1:1");
    let mut moved = claude("run-1");
    moved.network.proxy = Some("http://127.0.0.1:3128".into());
    assert_eq!(
        join_by(home, &repository(), &moved, &transport),
        Ok(Join::Moved)
    );
    assert_eq!(
        join_by(home, &repository(), &moved, &transport),
        Ok(Join::Held)
    );
    let other = RepositoryId("local-two".into());
    assert!(join_by(home, &other, &moved, &transport).is_err());
}

#[test]
fn a_refused_or_paired_home_is_left_as_it_was() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let (origin, asked) = service(vec![refused()]);
    let transport = transport(&origin);
    let join = || join_by(home, &repository(), &claude("run-1"), &transport);
    assert_eq!(join(), Ok(Join::Refused));
    asked.join().unwrap();
    assert!(!configured(home).unwrap());
    let machine = Machine {
        endpoint: Endpoint::Hosted,
        token: "laptop".into(),
        repository: repository(),
        cloud: None,
    };
    save(home, &machine).unwrap();
    assert_eq!(join(), Ok(Join::Paired));
    assert_eq!(run(home), None);
}

#[test]
fn processes_that_find_a_half_spent_token_renew_it_once() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    joined(home, true);
    let (origin, asked) = service(vec![grant("second")]);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let remote = remote(home, &origin);
            scope.spawn(move || assert_eq!(remote.token().as_deref(), Ok("second")));
        }
    });
    let asked = asked.join().unwrap();
    assert_eq!(routes(&asked), [RENEW]);
    assert!(
        asked[0]
            .headers
            .contains(&"authorization: bearer first".into())
    );
    assert!(!asked[0].headers.iter().any(|h| h.starts_with(KEY)));
}

#[test]
fn a_refused_token_is_replaced_and_the_request_sent_again() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    joined(home, false);
    // The run lapsed while the container slept, so renewing takes the key.
    let done = (200, "[]".to_owned());
    let (origin, asked) = service(vec![refused(), refused(), grant("second"), done]);
    let remote = remote(home, &origin);
    let reply: Vec<u8> = remote.post(EXCHANGE, &Renew {}).unwrap();
    assert!(reply.is_empty());
    assert!(!remote.pairing_denied());
    let asked = asked.join().unwrap();
    assert_eq!(routes(&asked), [EXCHANGE, RENEW, CLOUD, EXCHANGE]);
    assert!(
        asked[3]
            .headers
            .contains(&"authorization: bearer second".into())
    );
}

#[test]
fn only_a_refused_key_ends_the_run() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    joined(home, true);
    // Half spent is still good through an outage.
    let (origin, asked) = service(vec![(503, String::new())]);
    assert_eq!(remote(home, &origin).token().as_deref(), Ok("first"));
    asked.join().unwrap();
    let (origin, asked) = service(vec![refused(), refused()]);
    let remote = remote(home, &origin);
    assert_eq!(remote.token(), Err(DENIED));
    assert!(remote.pairing_denied());
    assert_eq!(routes(&asked.join().unwrap()), [RENEW, CLOUD]);
    // Nothing more is asked once refused.
    assert_eq!(remote.post::<()>(EXCHANGE, &Renew {}), Err(DENIED));
}

#[test]
fn a_run_that_lapsed_on_an_open_stream_joins_again() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    joined(home, false);
    let (origin, asked) = service(vec![refused(), grant("second")]);
    let remote = remote(home, &origin);
    remote.ended();
    assert_eq!(routes(&asked.join().unwrap()), [RENEW, CLOUD]);
    assert!(!remote.pairing_denied());
    assert_eq!(remote.token().as_deref(), Ok("second"));
}

#[test]
fn a_view_that_ended_with_its_token_can_open_again() {
    use substate_protocol::{SessionId, wire};
    let home = tempfile::tempdir().unwrap();
    joined(home.path(), false);
    let (origin, asked) = service(vec![(200, "{\"error\":401}\n".into())]);
    let (sender, receiver) = std::sync::mpsc::channel();
    let viewer = wire::Viewer {
        session: SessionId("one".into()),
        selector: wire::Selector::Status("test/login".into()),
    };
    let _stream = remote(home.path(), &origin)
        .watch(viewer, move |row| sender.send(row.err()).is_ok())
        .unwrap();
    assert_eq!(receiver.recv().unwrap(), Some("service unavailable"));
    asked.join().unwrap();
}

fn environment(set: &[(&str, &str)]) -> Option<Environment> {
    Environment::from(&|name| {
        set.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).into())
    })
}

#[test]
fn only_a_key_or_a_cloud_container_may_join() {
    const RUN: (&str, &str) = ("CLAUDE_CODE_REMOTE_SESSION_ID", "cse_1");
    assert!(environment(&[]).is_none());
    assert!(environment(&[(KEY_VARIABLE, " ")]).is_none());
    assert!(environment(&[("CLAUDE_CODE_REMOTE", "false"), RUN]).is_none());
    let cloud = environment(&[("CLAUDE_CODE_REMOTE", "true"), RUN]).unwrap();
    assert!(!cloud.has_key());
    assert_eq!(cloud.run.as_deref(), Some("cse_1"));
    let keyed = environment(&[(KEY_VARIABLE, "sbk_1\n"), RUN]).unwrap();
    assert_eq!(keyed.key.as_deref(), Some("sbk_1"));
    assert_eq!(keyed.run, None);
}

#[test]
fn a_container_uses_the_proxy_it_is_given_unless_told_to_skip_it() {
    const CLOUD: (&str, &str) = ("CLAUDE_CODE_REMOTE", "true");
    const PROXY: (&str, &str) = ("HTTPS_PROXY", "http://user:pass@127.0.0.1:3128");
    let proxy = |set: &[(&str, &str)]| environment(set).unwrap().network.proxy().is_some();
    assert!(proxy(&[CLOUD, PROXY]));
    assert!(proxy(&[
        CLOUD,
        PROXY,
        ("NO_PROXY", "localhost,.example.com")
    ]));
    for list in ["substate.dev", "localhost, *"] {
        assert!(!proxy(&[CLOUD, PROXY, ("NO_PROXY", list)]));
    }
    assert!(!proxy(&[CLOUD, ("HTTP_PROXY", "http://127.0.0.1:3128")]));
    assert!(!proxy(&[CLOUD, ("HTTPS_PROXY", "socks5://127.0.0.1:1080")]));
    // A file without a certificate is no trust store.
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("ca.pem");
    fs::write(&empty, "nothing").unwrap();
    let found = environment(&[CLOUD, ("SSL_CERT_FILE", empty.to_str().unwrap())]).unwrap();
    assert_ne!(found.network.roots, Some(empty));
}

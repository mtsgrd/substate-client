//! Each stream has a dedicated agent so its owner can interrupt
//! an in-flight TLS read without closing any ordinary service exchanges.
use super::{Remote, pairing, wire};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::net::UnixStream;
use substate_protocol::SessionId;

pub(super) const STALE: &str = "stream requires fresh reports";

pub struct EventStream(ureq::Agent);

impl EventStream {
    pub const CHANGED: u8 = 1;
    pub const RESCAN: u8 = 2;
}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.0.clone().shutdown();
    }
}

impl Remote {
    pub(super) fn spawn_stream(
        &self,
        listen: impl FnOnce(Self) + Send + 'static,
    ) -> io::Result<EventStream> {
        let mut remote = self.clone();
        let agent = ureq::Agent::new_with_config(self.transport.agent.config().clone());
        remote.transport.agent = agent.clone();
        std::thread::Builder::new()
            .name("substate-events".into())
            .spawn(move || listen(remote))?;
        Ok(EventStream(agent))
    }

    pub(super) fn event_source(
        &self,
        endpoint: &str,
        request: &impl serde::Serialize,
    ) -> Result<impl BufRead, &'static str> {
        self.stream(endpoint, request, "text/event-stream")?
            .ok_or("expected an event stream")
    }

    /// `released` hears each release of the client that the service says is
    /// out, on the stream's own thread.
    pub fn subscribe(
        &self,
        sessions: Vec<SessionId>,
        sink: UnixStream,
        released: fn(&str),
    ) -> io::Result<EventStream> {
        sink.set_nonblocking(true)?;
        self.spawn_stream(move |remote| {
            // Closing the writer wakes the daemon on every exit path.
            let _ = remote.listen(wire::Subscribe { sessions }, sink, released);
        })
    }

    fn listen(
        &self,
        subscription: wire::Subscribe,
        mut sink: UnixStream,
        released: fn(&str),
    ) -> io::Result<()> {
        let paired = self.repository.is_some();
        let endpoint = if paired {
            pairing::STREAM
        } else {
            wire::STREAM
        };
        let input = match self.event_source(endpoint, &subscription) {
            Ok(input) => input,
            Err(STALE) => return sink.write_all(&[EventStream::RESCAN]),
            Err(message) => return Err(io::Error::other(message)),
        };
        if revoked(input, &mut sink, released)? && paired {
            self.ended();
        }
        Ok(())
    }
}

// Both protocols use a single data line and a blank terminator. Never
// interpret a partial or multiline message as permission to launch work.
pub(super) fn next_event(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut buffer = String::new();
    let mut data = None;
    loop {
        buffer.clear();
        let n = input.by_ref().take(8192).read_line(&mut buffer)?;
        if n == 0 || !buffer.ends_with('\n') {
            return Ok(None);
        }
        let line = buffer.trim_end_matches(['\r', '\n']);
        if let Some(value) = line.strip_prefix("data:") {
            if data.is_some() {
                return Err(io::Error::other("expected one event data line"));
            }
            data = Some(value.strip_prefix(' ').unwrap_or(value).to_owned());
        } else if line.is_empty() && data.is_some() {
            return Ok(data);
        }
    }
}

// One byte means "read from your own cursor". A full pipe already has a
// pending invalidation. Comments keep the transport alive without waking IPC.
fn revoked(
    mut input: impl BufRead,
    mut sink: impl Write,
    mut released: impl FnMut(&str),
) -> io::Result<bool> {
    while let Some(event) = next_event(&mut input)? {
        match event.as_str() {
            wire::READY | wire::CHANGED => match sink.write_all(&[EventStream::CHANGED]) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                result => result?,
            },
            wire::REVOKED => return Ok(true),
            other => {
                if let Some(version) = other.strip_prefix(wire::RELEASE) {
                    released(version);
                }
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufReader, Cursor},
        net::{TcpListener, TcpStream},
        time::Duration,
    };
    use substate_protocol::groups::{self, Request};
    const TIMEOUT: Option<Duration> = Some(Duration::from_secs(3));

    #[test]
    fn only_complete_invalidation_events_wake_the_daemon() {
        let mut bytes = vec![];
        let input = b": heartbeat\n\ndata: ready\r\n\r\n: ping\n\ndata:changed\n\ndata: secret\n\ndata: revoked\n\n";
        assert!(revoked(Cursor::new(input), &mut bytes, |_| ()).unwrap());
        assert_eq!(bytes, [1, 1]);
        assert!(!revoked(Cursor::new(b"data: changed\n"), &mut bytes, |_| ()).unwrap());
        assert_eq!(bytes.len(), 2);
    }

    #[test]
    fn a_release_is_told_apart_and_wakes_no_session() {
        let (mut bytes, mut heard) = (vec![], vec![]);
        let input = Cursor::new(b"data: release 0.1.21\n\ndata: released\n\n");
        revoked(input, &mut bytes, |version| heard.push(version.to_owned())).unwrap();
        assert_eq!((heard, bytes), (vec!["0.1.21".to_owned()], vec![]));
    }

    fn fixture(paired: bool) -> (Remote, TcpListener) {
        use crate::remote::{Access, Endpoint};
        use substate_protocol::RepositoryId;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut transport = Endpoint::Hosted.connect();
        transport.origin = format!("http://{}", server.local_addr().unwrap());
        let client = Remote {
            transport,
            access: Access::Fixed("fixture".into()),
            repository: paired.then(|| RepositoryId("local".into())),
        };
        (client, server)
    }

    fn receive(
        server: &TcpListener,
        route: &str,
        paired: bool,
        stream: bool,
        body: &impl serde::Serialize,
    ) -> TcpStream {
        let (connection, _) = server.accept().unwrap();
        connection.set_read_timeout(TIMEOUT).unwrap();
        let mut request = BufReader::new(&connection);
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            assert!(request.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            headers.push(line.trim().to_ascii_lowercase());
        }
        assert_eq!(headers[0], format!("post {route} http/1.1"));
        assert!(headers.contains(&"authorization: bearer fixture".into()));
        assert_eq!(
            headers.contains(&"accept: text/event-stream".into()),
            stream
        );
        let (name, value) = wire::GUARD;
        assert_eq!(headers.contains(&format!("{name}: {value}")), paired);
        let body = serde_json::to_vec(body).unwrap();
        assert!(headers.contains(&format!("content-length: {}", body.len())));
        let mut bytes = vec![0; body.len()];
        request.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, body);
        connection
    }

    fn local_stream(paired: bool) -> (Remote, EventStream, UnixStream, TcpStream) {
        let (client, server) = fixture(paired);
        let sessions = vec![SessionId("one".into()), SessionId("two".into())];
        let (reader, writer) = UnixStream::pair().unwrap();
        reader.set_read_timeout(TIMEOUT).unwrap();
        let handle = client.subscribe(sessions.clone(), writer, |_| ()).unwrap();
        let route = if paired {
            pairing::STREAM
        } else {
            wire::STREAM
        };
        let connection = receive(&server, route, paired, true, &wire::Subscribe { sessions });
        (client, handle, reader, connection)
    }

    const HEADERS: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n";

    #[test]
    fn group_admission_keeps_its_stream_open_through_finish_on_both_routes() {
        let name = "staging".to_owned();
        let job = "ab".repeat(16);
        let session = substate_protocol::SessionId("task".into());
        let run = Request::Run {
            name: name.clone(),
            limit: 2,
            job: job.clone(),
            session: Some(session.clone()),
        };
        let finish = Request::Finish {
            name: name.clone(),
            job: job.clone(),
        };
        for paired in [false, true] {
            let (client, server) = fixture(paired);
            let route = if paired {
                groups::PAIRED
            } else {
                groups::OPERATOR
            };
            std::thread::scope(|scope| {
                let admission =
                    scope.spawn(|| client.admit(&name, 2, &job, Some(session.clone()), || {}));
                let mut stream = receive(&server, route, paired, true, &run);
                stream.write_all(HEADERS).unwrap();
                if paired {
                    stream
                        .write_all(b"data: waiting\n\n: keepalive\n\n")
                        .unwrap();
                    assert!(!admission.is_finished());
                }
                stream.write_all(b"data: granted\r\n\r\n").unwrap();
                let guard = admission.join().unwrap().unwrap();
                let completion = scope.spawn(|| client.groups(&finish));
                let mut post = receive(&server, route, paired, false, &finish);
                stream.set_nonblocking(true).unwrap();
                assert_eq!(
                    stream.peek(&mut [0]).unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
                stream.set_nonblocking(false).unwrap();
                post.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]")
                    .unwrap();
                assert_eq!(completion.join().unwrap().unwrap(), vec![]);
                drop(guard);
                assert_eq!(stream.read(&mut [0]).unwrap(), 0);
            });
        }
    }

    #[test]
    fn group_admission_reports_a_missing_group_and_never_grants_on_disconnect() {
        let job = "11".repeat(16);
        let request = Request::Run {
            name: "test".into(),
            limit: 1,
            job: job.clone(),
            session: None,
        };
        let gone = b"HTTP/1.1 404 Error\r\nContent-Length: 0\r\n\r\n".to_vec();
        let cut = [HEADERS, b"data: waiting\n\ndata: granted\n"].concat();
        for (reply, missing) in [(gone, true), (cut, false)] {
            let (client, server) = fixture(true);
            let refused = std::thread::scope(|scope| {
                let entry = scope.spawn(|| client.admit("test", 1, &job, None, || {}));
                let mut stream = receive(&server, groups::PAIRED, true, true, &request);
                stream.write_all(&reply).unwrap();
                drop(stream);
                entry.join().unwrap().err().unwrap().to_string()
            });
            assert_eq!(refused.contains("substate/queues/NAME"), missing);
        }
    }

    #[test]
    fn dropping_a_stream_interrupts_an_idle_reader_immediately() {
        let (client, handle, mut reader, mut connection) = local_stream(false);
        connection.write_all(HEADERS).unwrap();
        connection.write_all(b"data: ready\n\n: ping\n\n").unwrap();
        reader.read_exact(&mut [0]).unwrap();
        drop(handle);
        assert_eq!(connection.read(&mut [0]).unwrap(), 0);
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        assert!(!client.pairing_denied());
    }

    #[test]
    fn paired_revocation_stops_future_requests_without_another_read() {
        for unauthorized in [false, true] {
            let (client, _handle, mut reader, mut connection) = local_stream(true);
            if unauthorized {
                connection
                    .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                    .unwrap();
            } else {
                connection.write_all(HEADERS).unwrap();
                connection.write_all(b"data: revoked\n\n").unwrap();
            }
            assert_eq!(reader.read(&mut [0]).unwrap(), 0);
            assert!(client.pairing_denied());
        }
    }

    #[test]
    fn only_a_stale_subscription_requests_a_fresh_report() {
        for paired in [false, true] {
            for status in [403, 409] {
                let (client, _handle, mut reader, mut connection) = local_stream(paired);
                write!(
                    connection,
                    "HTTP/1.1 {status} Error\r\nContent-Length: 0\r\n\r\n"
                )
                .unwrap();
                let mut bytes = vec![];
                reader.read_to_end(&mut bytes).unwrap();
                assert!(!client.pairing_denied());
                if status == 409 {
                    assert_eq!(bytes, [EventStream::RESCAN]);
                } else {
                    assert!(bytes.is_empty());
                }
            }
        }
    }
}

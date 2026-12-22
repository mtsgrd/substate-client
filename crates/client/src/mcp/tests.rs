use super::*;
use std::sync::mpsc;

/// Stands in for the daemon: a test sends each batch a watch would hear.
struct Fake {
    changes: Mutex<mpsc::Receiver<io::Result<Vec<Value>>>>,
    firsts: Mutex<Vec<bool>>,
}

impl Keys for Fake {
    fn read(&self, key: &str) -> io::Result<Value> {
        if key == "missing/key" {
            return Err(io::Error::other("no such key"));
        }
        Ok(record(key, 3))
    }

    fn set(&self, key: &str, value: &Value) -> io::Result<Value> {
        let mut saved = record(key, 4);
        saved["value"] = value.clone();
        Ok(saved)
    }

    fn changes(&self, first: bool) -> io::Result<Vec<Value>> {
        lock(&self.firsts).push(first);
        lock(&self.changes)
            .recv()
            .unwrap_or_else(|_| Err(io::Error::other("watch ended")))
    }
}

/// What the server wrote, and a signal for each write from its threads.
#[derive(Clone, Default)]
struct Out(Arc<(Mutex<Vec<u8>>, Condvar)>);

impl Write for Out {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        lock(&self.0.0).extend_from_slice(bytes);
        self.0.1.notify_all();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Each whole line written so far: a line still being written waits.
fn parse(bytes: &[u8]) -> Vec<Value> {
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| line.ends_with(b"\n"))
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

impl Out {
    fn lines(&self) -> Vec<Value> {
        parse(&lock(&self.0.0))
    }

    /// Wait for the first line matching, from the server's own threads.
    fn line(&self, matches: impl Fn(&Value) -> bool) -> Value {
        let found = |bytes: &Vec<u8>| parse(bytes).into_iter().find(&matches);
        let (bytes, _) = self
            .0
            .1
            .wait_timeout_while(lock(&self.0.0), Duration::from_secs(5), |b| {
                found(b).is_none()
            })
            .unwrap();
        found(&bytes).unwrap_or_else(|| panic!("no such line in {:?}", parse(&bytes)))
    }

    fn answer(&self, id: i64) -> Value {
        self.line(|line| line["id"] == id && line.get("method").is_none())
    }
}

/// Wait until the server's feed says so, as its watch and streams change it.
fn feed<K: Keys>(server: &Server<K, Out>, done: impl Fn(&Feed) -> bool) {
    let shared = &server.shared;
    let (feed, _) = shared
        .changed
        .wait_timeout_while(lock(&shared.feed), Duration::from_secs(5), |f| !done(f))
        .unwrap();
    assert!(done(&feed), "the feed never got there");
}

fn record(key: &str, version: u64) -> Value {
    json!({"key": key, "version": version, "value": "ready",
        "source": {"kind": "session", "id": "author", "at": 1_700_000_002}})
}

fn server() -> (Server<Fake, Out>, Out, mpsc::Sender<io::Result<Vec<Value>>>) {
    let (send, receive) = mpsc::channel();
    let out = Out::default();
    let keys = Fake {
        changes: Mutex::new(receive),
        firsts: Mutex::default(),
    };
    (Server::new(keys, out.clone()), out, send)
}

/// A modern request: its revision and capabilities in `_meta`.
fn request(server: &Server<Fake, Out>, id: i64, method: &str, mut params: Value) {
    params["_meta"] = json!({VERSION: MODERN,
        "io.modelcontextprotocol/clientCapabilities": {"extensions": {EVENTS: {}}}});
    let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    server.handle(&message.to_string());
}

#[test]
fn discovery_offers_the_events_extension_and_the_tools() {
    let (server, out, _changes) = server();
    request(&server, 1, "server/discover", json!({}));
    let result = &out.answer(1)["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"][0], MODERN);
    assert_eq!(result["capabilities"]["extensions"][EVENTS], json!({}));
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "substate"
    );
    request(&server, 2, "events/list", json!({}));
    let event = &out.answer(2)["result"]["events"][0];
    assert_eq!(event["name"], EVENT);
    assert_eq!(event["delivery"], json!(["push", "poll"]));
    request(&server, 3, "tools/list", json!({}));
    let names: Vec<_> = out.answer(3)["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].clone())
        .collect();
    assert_eq!(names, [json!("read_key"), json!("set_key")]);
}

#[test]
fn a_request_names_a_revision_this_server_serves() {
    let (server, out, _changes) = server();
    server.handle(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#);
    assert_eq!(out.answer(1)["error"]["code"], INVALID_PARAMS);
    server.handle(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list",
            "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"1900-01-01"}}}"#,
    );
    let error = &out.answer(2)["error"];
    assert_eq!(error["code"], UNSUPPORTED_VERSION);
    assert_eq!(error["data"]["requested"], "1900-01-01");
    assert_eq!(error["data"]["supported"], supported());
    server.handle("not json");
    assert_eq!(
        out.line(|line| line["id"].is_null())["error"]["code"],
        -32700
    );
}

#[test]
fn an_earlier_client_gets_the_tools_after_initialize() {
    let (server, out, _changes) = server();
    server.handle(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18",
            "capabilities":{},"clientInfo":{"name":"older","version":"1"}}}"#,
    );
    let result = &out.answer(1)["result"];
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert_eq!(result["serverInfo"]["name"], "substate");
    server.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    server.handle(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"read_key","arguments":{"key":"deploy/web"}}}"#,
    );
    assert_eq!(out.answer(2)["result"]["structuredContent"]["version"], 3);
}

#[test]
fn tools_read_and_set_a_key_and_say_why_one_failed() {
    let (server, out, _changes) = server();
    let call = |id, name, arguments| {
        request(
            &server,
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        );
        out.answer(id)["result"].clone()
    };
    let read = call(1, "read_key", json!({"key": "deploy/web"}));
    assert_eq!(read["structuredContent"], record("deploy/web", 3));
    assert_eq!(
        read["content"][0]["text"],
        record("deploy/web", 3).to_string()
    );
    let set = call(
        2,
        "set_key",
        json!({"key": "deploy/web", "value": {"url": "x"}}),
    );
    assert_eq!(set["structuredContent"]["value"], json!({"url": "x"}));
    assert_eq!(set["structuredContent"]["version"], 4);
    let failed = call(3, "read_key", json!({"key": "missing/key"}));
    assert_eq!(failed["isError"], true);
    assert_eq!(failed["content"][0]["text"], "no such key");
    assert_eq!(call(4, "set_key", json!({"key": "a"}))["isError"], true);
}

#[test]
fn a_poll_from_now_starts_the_watch_and_hears_nothing_yet() {
    let (server, out, _changes) = server();
    request(
        &server,
        1,
        "events/poll",
        json!({"name": EVENT, "cursor": null}),
    );
    let first = out.answer(1)["result"].clone();
    assert_eq!(first["events"], json!([]));
    assert_eq!(first["cursor"], "0");
    assert_eq!(first["nextPollMs"], POLL_MS);
    assert!(lock(&server.shared.feed).watching);
}

#[test]
fn polls_page_through_changes_as_events() {
    let (server, out, changes) = server();
    request(
        &server,
        1,
        "events/poll",
        json!({"name": EVENT, "cursor": null}),
    );
    out.answer(1);
    let batch = vec![record("deploy/web", 2), record("checks/lint", 7)];
    changes.send(Ok(batch)).unwrap();
    feed(&server, |f| f.head == 2);
    // The subscription started the session's watch of every key.
    assert!(lock(&server.shared.keys.firsts)[0]);
    let page = json!({"name": EVENT, "cursor": "0", "maxEvents": 1});
    request(&server, 2, "events/poll", page);
    let page = out.answer(2)["result"].clone();
    assert_eq!(
        (&page["hasMore"], &page["cursor"]),
        (&json!(true), &json!("1"))
    );
    let event = &page["events"][0];
    assert_eq!(event["eventId"], "deploy/web@2");
    assert_eq!(event["name"], EVENT);
    assert_eq!(event["timestamp"], "2023-11-14T22:13:22Z");
    assert_eq!(event["data"], record("deploy/web", 2));
    request(
        &server,
        3,
        "events/poll",
        json!({"name": EVENT, "cursor": "1"}),
    );
    let rest = out.answer(3)["result"].clone();
    assert_eq!(rest["events"][0]["eventId"], "checks/lint@7");
    assert_eq!(
        (&rest["cursor"], &rest["hasMore"]),
        (&json!("2"), &json!(false))
    );
}

#[test]
fn a_cursor_from_an_earlier_server_is_told_it_may_have_missed_changes() {
    let (server, out, _changes) = server();
    request(
        &server,
        1,
        "events/poll",
        json!({"name": EVENT, "cursor": "40"}),
    );
    let result = &out.answer(1)["result"];
    assert_eq!(
        (result["cursor"].clone(), result["truncated"].clone()),
        (json!("0"), json!(true))
    );
    request(
        &server,
        2,
        "events/stream",
        json!({"name": EVENT, "cursor": "40"}),
    );
    let active = out.line(|line| line["method"] == "notifications/events/active");
    assert_eq!(active["params"]["truncated"], true);
    assert_eq!(active["params"]["cursor"], "0");
}

fn event_of(id: i64) -> impl Fn(&Value) -> bool {
    move |line| {
        line["method"] == "notifications/events/event"
            && line["params"]["_meta"][SUBSCRIPTION] == id
    }
}

#[test]
fn a_stream_delivers_changes_and_beats_between_them() {
    let (server, out, changes) = server();
    request(
        &server,
        7,
        "events/stream",
        json!({"name": EVENT, "heartbeatMs": 1000}),
    );
    let active = out.line(|line| line["method"] == "notifications/events/active");
    assert_eq!(active["params"]["_meta"][SUBSCRIPTION], 7);
    assert_eq!(active["params"]["heartbeatMs"], 1000);
    changes.send(Ok(vec![record("deploy/web", 2)])).unwrap();
    let event = out.line(event_of(7));
    assert_eq!(event["params"]["eventId"], "deploy/web@2");
    assert_eq!(event["params"]["cursor"], "1");
    let beat = out.line(|line| line["method"] == "notifications/events/heartbeat");
    assert_eq!(beat["params"]["cursor"], "1");
}

#[test]
fn a_cancelled_stream_delivers_nothing_more() {
    let (server, out, changes) = server();
    request(&server, 7, "events/stream", json!({"name": EVENT}));
    out.line(|line| line["method"] == "notifications/events/active");
    let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled",
        "params":{"requestId":7}});
    server.handle(&cancel.to_string());
    feed(&server, |f| f.cancelled.is_empty());
    request(&server, 8, "events/stream", json!({"name": EVENT}));
    out.line(|line| line["params"]["_meta"][SUBSCRIPTION] == 8);
    changes.send(Ok(vec![record("deploy/web", 3)])).unwrap();
    // The stream opened after the cancel hears the change; the cancelled
    // one had ended before it happened.
    out.line(event_of(8));
    let lines = out.lines();
    assert!(!lines.iter().any(event_of(7)));
}

#[test]
fn a_watch_that_ends_ends_its_streams_and_the_next_subscription_restarts_it() {
    let (server, out, changes) = server();
    request(&server, 1, "events/stream", json!({"name": EVENT}));
    out.line(|line| line["method"] == "notifications/events/active");
    changes
        .send(Err(io::Error::other("session ended")))
        .unwrap();
    let ended = out.line(|line| line["method"] == "notifications/events/terminated");
    assert_eq!(ended["params"]["error"]["message"], "session ended");
    request(
        &server,
        2,
        "events/poll",
        json!({"name": EVENT, "cursor": "0"}),
    );
    assert_eq!(out.answer(2)["result"]["cursor"], "0");
    changes.send(Ok(vec![record("deploy/web", 2)])).unwrap();
    feed(&server, |f| f.head == 1);
}

#[test]
fn unknown_events_and_webhooks_are_refused() {
    let (server, out, _changes) = server();
    request(&server, 1, "events/stream", json!({"name": "other.event"}));
    assert_eq!(out.answer(1)["error"]["code"], NOT_FOUND);
    request(
        &server,
        2,
        "events/poll",
        json!({"name": EVENT, "cursor": 5}),
    );
    assert_eq!(out.answer(2)["error"]["code"], INVALID_PARAMS);
    request(&server, 3, "events/subscribe", json!({"name": EVENT}));
    assert_eq!(out.answer(3)["error"]["data"]["value"], "webhook");
    request(&server, 4, "resources/list", json!({}));
    assert_eq!(out.answer(4)["error"]["code"], -32601);
}

#[test]
fn timestamps_are_utc() {
    assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(timestamp(1_798_761_599), "2026-12-31T23:59:59Z");
}

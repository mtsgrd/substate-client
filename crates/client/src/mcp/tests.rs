use super::*;
use std::sync::mpsc;

/// Stands in for the daemon: a test sends each batch a watch would hear.
struct Fake {
    changes: Mutex<mpsc::Receiver<io::Result<Vec<Value>>>>,
}

impl Keys for Fake {
    fn read(&self, key: &str) -> io::Result<Value> {
        if key == "missing/key" {
            return Err(io::Error::other("no such key"));
        }
        Ok(record(key, 3))
    }

    fn set(&self, key: &str, value: &Value, _: Option<&str>) -> io::Result<Value> {
        let mut saved = record(key, 4);
        saved["value"] = value.clone();
        Ok(saved)
    }

    fn changes(&self) -> io::Result<Vec<Value>> {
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

/// A server, what it wrote, and what its session's watch hears.
struct Talk {
    server: Server<Fake, Out>,
    out: Out,
    changes: mpsc::Sender<io::Result<Vec<Value>>>,
}

fn talk() -> Talk {
    let (changes, receive) = mpsc::channel();
    let out = Out::default();
    let keys = Fake {
        changes: Mutex::new(receive),
    };
    let server = Server::new(keys, out.clone());
    Talk {
        server,
        out,
        changes,
    }
}

/// The method of what the server says of a stream.
fn of(what: &str) -> impl Fn(&Value) -> bool {
    let method = format!("notifications/events/{what}");
    move |line| line["method"] == method
}

fn event_of(id: i64) -> impl Fn(&Value) -> bool {
    move |line| of("event")(line) && line["params"]["_meta"][SUBSCRIPTION] == id
}

impl Talk {
    /// A modern request: its revision and capabilities in `_meta`.
    fn request(&self, id: i64, method: &str, mut params: Value) {
        params["_meta"] = json!({VERSION: MODERN,
            "io.modelcontextprotocol/clientCapabilities": {"extensions": {EVENTS: {}}}});
        self.old(id, method, &params);
    }

    /// A request as an earlier client makes it, and its answer.
    fn old(&self, id: i64, method: &str, params: &Value) {
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.server.handle(&message.to_string());
    }

    /// What a modern request is answered.
    fn asks(&self, method: &str, params: Value) -> Value {
        self.request(1, method, params);
        self.out.answer(1)
    }

    fn calls(&self, tool: &str, arguments: Value) -> Value {
        let params = json!({"name": tool, "arguments": arguments});
        self.asks("tools/call", params)["result"].take()
    }

    fn polls(&self, cursor: Value) -> Value {
        let params = json!({"name": EVENT, "cursor": cursor, "maxEvents": 1});
        self.asks("events/poll", params)["result"].take()
    }

    /// Opens a stream, and what it says as it begins.
    fn streams(&self, id: i64, mut params: Value) -> Value {
        params["name"] = EVENT.into();
        self.request(id, "events/stream", params);
        let begun =
            |line: &Value| of("active")(line) && line["params"]["_meta"][SUBSCRIPTION] == id;
        self.out.line(begun)["params"].take()
    }

    /// Cancels a stream, which has ended by the time this returns.
    fn cancels(&self, id: i64) {
        let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled",
            "params":{"requestId":id}});
        self.server.handle(&cancel.to_string());
        feed(&self.server, |f| f.cancelled.is_empty());
    }

    fn hears(&self, records: &[Value]) {
        self.changes.send(Ok(records.to_vec())).unwrap();
    }
}

#[test]
fn discovery_offers_the_events_extension() {
    let result = talk().asks("server/discover", json!({}))["result"].take();
    let server = &result["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"][0], MODERN);
    assert_eq!(result["capabilities"]["extensions"][EVENTS], json!({}));
    assert_eq!(server["name"], "substate");
}

#[test]
fn the_one_event_is_pushed_or_polled() {
    let listed = talk().asks("events/list", json!({}));
    let event = &listed["result"]["events"][0];
    assert_eq!(event["name"], EVENT);
    assert_eq!(event["delivery"], json!(["push", "poll"]));
}

#[test]
fn the_tools_read_and_set_a_key() {
    let listed = talk().asks("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|tool| &tool["name"]).collect();
    assert_eq!(names, ["read_key", "set_key"]);
}

#[test]
fn a_request_without_a_revision_is_refused() {
    let talk = talk();
    talk.old(1, "tools/list", &json!({}));
    assert_eq!(talk.out.answer(1)["error"]["code"], INVALID_PARAMS);
}

#[test]
fn a_request_with_another_revision_is_told_which_are_served() {
    let talk = talk();
    talk.old(1, "tools/list", &json!({"_meta": {VERSION: "1900-01-01"}}));
    let error = talk.out.answer(1)["error"].take();
    assert_eq!(error["code"], UNSUPPORTED_VERSION);
    assert_eq!(error["data"]["requested"], "1900-01-01");
    assert_eq!(error["data"]["supported"], supported());
}

#[test]
fn what_is_not_json_is_refused() {
    let talk = talk();
    talk.server.handle("not json");
    let refused = talk.out.line(|line| line["id"].is_null());
    assert_eq!(refused["error"]["code"], -32700);
}

/// A talk with a client from before revisions were sent with each request.
fn earlier() -> Talk {
    let talk = talk();
    let hello = json!({"protocolVersion":"2025-06-18", "capabilities":{},
        "clientInfo":{"name":"older","version":"1"}});
    talk.old(1, "initialize", &hello);
    talk
}

#[test]
fn an_earlier_client_is_answered_in_its_revision() {
    let result = earlier().out.answer(1)["result"].take();
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert_eq!(result["serverInfo"]["name"], "substate");
}

#[test]
fn an_earlier_client_gets_the_tools_after_initialize() {
    let talk = earlier();
    let initialized = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    talk.server.handle(initialized);
    let read = json!({"name":"read_key","arguments":{"key":"deploy/web"}});
    talk.old(2, "tools/call", &read);
    let answer = talk.out.answer(2);
    assert_eq!(answer["result"]["structuredContent"]["version"], 3);
}

#[test]
fn a_key_is_read_as_data_and_as_text() {
    let read = talk().calls("read_key", json!({"key": "deploy/web"}));
    let held = record("deploy/web", 3);
    assert_eq!(read["structuredContent"], held);
    assert_eq!(read["content"][0]["text"], held.to_string());
}

#[test]
fn a_key_is_set_to_any_json() {
    let value = json!({"url": "x"});
    let set = talk().calls("set_key", json!({"key": "deploy/web", "value": value}));
    assert_eq!(set["structuredContent"]["value"], value);
    assert_eq!(set["structuredContent"]["version"], 4);
}

#[test]
fn a_tool_says_why_it_failed() {
    let failed = talk().calls("read_key", json!({"key": "missing/key"}));
    assert_eq!(failed["isError"], true);
    assert_eq!(failed["content"][0]["text"], "no such key");
}

#[test]
fn a_key_is_not_set_without_a_value() {
    assert_eq!(
        talk().calls("set_key", json!({"key": "a"}))["isError"],
        true
    );
}

#[test]
fn a_poll_from_now_starts_the_watch_and_hears_nothing_yet() {
    let talk = talk();
    let first = talk.polls(Value::Null);
    assert_eq!(first["events"], json!([]));
    assert_eq!(first["cursor"], "0");
    assert_eq!(first["nextPollMs"], POLL_MS);
    assert!(lock(&talk.server.shared.feed).watching);
}

/// What a poll from this cursor gives, two changes after the first poll.
fn polled(cursor: &str) -> Value {
    let talk = talk();
    talk.polls(Value::Null);
    talk.hears(&[record("deploy/web", 2), record("checks/lint", 7)]);
    feed(&talk.server, |f| f.head == 2);
    talk.request(
        2,
        "events/poll",
        json!({"name": EVENT, "cursor": cursor, "maxEvents": 1}),
    );
    talk.out.answer(2)["result"].take()
}

#[test]
fn a_poll_gives_a_page_of_changes_and_says_there_are_more() {
    let page = polled("0");
    assert_eq!(page["events"][0]["eventId"], "deploy/web@2");
    assert_eq!(page["cursor"], "1");
    assert_eq!(page["hasMore"], true);
}

#[test]
fn a_poll_goes_on_from_its_cursor() {
    let page = polled("1");
    assert_eq!(page["events"][0]["eventId"], "checks/lint@7");
    assert_eq!(page["cursor"], "2");
    assert_eq!(page["hasMore"], false);
}

#[test]
fn an_event_carries_the_key_as_it_is_and_when_it_changed() {
    let event = polled("0")["events"][0].take();
    assert_eq!(event["name"], EVENT);
    assert_eq!(event["timestamp"], "2023-11-14T22:13:22Z");
    assert_eq!(event["data"], record("deploy/web", 2));
}

#[test]
fn a_cursor_from_an_earlier_server_is_told_it_may_have_missed_changes() {
    let talk = talk();
    let polled = talk.polls(json!("40"));
    let begun = talk.streams(2, json!({"cursor": "40"}));
    for told in [polled, begun] {
        assert_eq!(told["truncated"], true);
        assert_eq!(told["cursor"], "0");
    }
}

#[test]
fn a_stream_says_how_often_it_beats() {
    let begun = talk().streams(7, json!({"heartbeatMs": 1000}));
    assert_eq!(begun["heartbeatMs"], 1000);
}

#[test]
fn a_stream_delivers_changes_and_beats_between_them() {
    let talk = talk();
    talk.streams(7, json!({"heartbeatMs": 1000}));
    talk.hears(&[record("deploy/web", 2)]);
    let event = talk.out.line(event_of(7));
    let beat = talk.out.line(of("heartbeat"));
    assert_eq!(event["params"]["eventId"], "deploy/web@2");
    assert_eq!(event["params"]["cursor"], "1");
    assert_eq!(beat["params"]["cursor"], "1");
}

#[test]
fn a_cancelled_stream_delivers_nothing_more() {
    let talk = talk();
    talk.streams(7, json!({}));
    talk.cancels(7);
    // One opened after the cancel hears the change.
    talk.streams(8, json!({}));
    talk.hears(&[record("deploy/web", 3)]);
    talk.out.line(event_of(8));
    assert!(!talk.out.lines().iter().any(event_of(7)));
}

/// One whose watch ended under an open stream.
fn ended() -> Talk {
    let talk = talk();
    talk.streams(7, json!({}));
    let ended = io::Error::other("session ended");
    talk.changes.send(Err(ended)).unwrap();
    talk.out.line(of("terminated"));
    talk
}

#[test]
fn a_watch_that_ends_ends_its_streams_and_says_why() {
    let ended = ended().out.line(of("terminated"));
    assert_eq!(ended["params"]["error"]["message"], "session ended");
}

#[test]
fn the_next_subscription_starts_an_ended_watch_again() {
    let talk = ended();
    let polled = talk.polls(json!("0"));
    talk.hears(&[record("deploy/web", 2)]);
    feed(&talk.server, |f| f.head == 1);
    assert_eq!(polled["cursor"], "0");
}

#[test]
fn unknown_events_methods_and_cursors_are_refused() {
    for (method, params, code) in [
        ("events/stream", json!({"name": "other.event"}), NOT_FOUND),
        (
            "events/poll",
            json!({"name": EVENT, "cursor": 5}),
            INVALID_PARAMS,
        ),
        ("resources/list", json!({}), -32601),
    ] {
        assert_eq!(talk().asks(method, params)["error"]["code"], code);
    }
}

#[test]
fn a_webhook_is_refused_by_its_name() {
    let refused = talk().asks("events/subscribe", json!({"name": EVENT}));
    assert_eq!(refused["error"]["data"]["value"], "webhook");
}

#[test]
fn timestamps_are_utc() {
    assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(timestamp(1_798_761_599), "2026-12-31T23:59:59Z");
}

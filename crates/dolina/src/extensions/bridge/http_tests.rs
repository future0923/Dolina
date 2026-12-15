use super::*;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Receiver, channel};
use std::thread;

#[derive(Default)]
struct State {
    sessions: AtomicUsize,
    lists: AtomicUsize,
    calls: AtomicUsize,
    gets: AtomicUsize,
    expire: AtomicBool,
    revoked: AtomicBool,
}

struct Fixture {
    addr: SocketAddr,
    state: Arc<State>,
    streams: Receiver<(String, TcpStream)>,
    worker: Option<thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl Fixture {
    fn new(push: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(State::default());
        let counters = state.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let (send, streams) = channel();
        let worker = thread::spawn(move || {
            for socket in listener.incoming() {
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                let mut socket = socket.unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut head).unwrap() == 0 {
                        break;
                    }
                }
                let head = head.to_ascii_lowercase();
                assert!(head.contains("x-fixture: demo\r\n"));
                if head.starts_with("get ") {
                    counters.gets.fetch_add(1, Ordering::SeqCst);
                    if push {
                        assert!(head.contains("mcp-session-id: session-"));
                        assert!(head.contains("mcp-protocol-version: 2025-03-26"));
                        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
                        send.send((head, socket)).unwrap();
                    } else {
                        write_reply(&mut socket, "405 Method Not Allowed", "", "");
                    }
                    continue;
                }
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut data = vec![0; length];
                reader.read_exact(&mut data).unwrap();
                let frame: Value = serde_json::from_slice(&data).unwrap();
                let mut extra = String::from("Content-Type: application/json\r\n");
                let result = match frame["method"].as_str().unwrap() {
                    "initialize" => {
                        let id = counters.sessions.fetch_add(1, Ordering::SeqCst) + 1;
                        extra.push_str(&format!("Mcp-Session-Id: session-{id}\r\n"));
                        json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":true}}})
                    }
                    "notifications/initialized" => {
                        write_reply(&mut socket, "202 Accepted", "", "");
                        continue;
                    }
                    "tools/list" => {
                        counters.lists.fetch_add(1, Ordering::SeqCst);
                        if counters.revoked.load(Ordering::SeqCst) {
                            json!({"tools":[]})
                        } else {
                            json!({"tools":[{"name":"lookup","annotations":{"readOnlyHint":true}}]})
                        }
                    }
                    "tools/call" => {
                        counters.calls.fetch_add(1, Ordering::SeqCst);
                        json!({"ok":true})
                    }
                    method => panic!("unexpected {method}"),
                };
                if counters.expire.swap(false, Ordering::SeqCst) {
                    write_reply(&mut socket, "404 Not Found", "", "");
                    continue;
                }
                let body = json!({"jsonrpc":"2.0","id":frame["id"],"result":result}).to_string();
                if frame["method"] == "tools/call" {
                    let body = format!(
                        "data: {{\"method\":\"notifications/tools/list_changed\"}}\n\ndata: {body}\n\n"
                    );
                    write_reply(
                        &mut socket,
                        "200 OK",
                        "Content-Type: text/event-stream\r\n",
                        &body,
                    );
                } else {
                    write_reply(&mut socket, "200 OK", &extra, &body);
                }
            }
        });
        Self {
            addr,
            state,
            streams,
            worker: Some(worker),
            stop,
        }
    }

    fn open(&self) -> Upstream {
        Upstream::open(
            &Transport::Http {
                url: format!("http://{}/mcp", self.addr),
            },
            Path::new("."),
            Some(("x-fixture", "demo")),
        )
        .unwrap()
    }

    fn stream(&self) -> (String, TcpStream) {
        self.streams.recv_timeout(Duration::from_secs(4)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        let _ = self.worker.take().unwrap().join();
    }
}

fn write_reply(socket: &mut TcpStream, status: &str, headers: &str, body: &str) {
    write!(
        socket,
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn until(mut predicate: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while !predicate() {
        assert!(
            Instant::now() < end,
            "MCP notification state did not settle"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn http_notifications_reconnect_resume_and_close_on_reap() {
    let fixture = Fixture::new(true);
    let mut wire = fixture.open();
    let (_, mut stream) = fixture.stream();
    until(|| wire.tool_catalog.lock().unwrap().notifications);
    wire.list_tools().unwrap();
    wire.list_tools().unwrap();
    assert_eq!(fixture.state.lists.load(Ordering::SeqCst), 1);
    fixture.state.revoked.store(true, Ordering::SeqCst);
    assert!(wire.tools_checked(&|| Ok(())).unwrap().is_empty());
    stream.write_all(b"id: offset-5\r\ndata: {\"method\":\r\ndata: \"notifications/tools/list_changed\"}\r\n\r\n").unwrap();
    until(|| wire.tool_catalog.lock().unwrap().latest.is_none());
    assert!(wire.list_tools().unwrap().is_empty());
    wire.call("tools/call", json!({}), CALL_TIME).unwrap();
    assert!(wire.tool_catalog.lock().unwrap().latest.is_none());
    drop(stream);
    until(|| !wire.tool_catalog.lock().unwrap().notifications);
    let count = fixture.state.lists.load(Ordering::SeqCst);
    wire.list_tools().unwrap();
    wire.list_tools().unwrap();
    assert_eq!(fixture.state.lists.load(Ordering::SeqCst), count + 2);
    let (head, mut stream) = fixture.stream();
    assert!(head.contains("last-event-id: offset-5"));
    until(|| wire.tool_catalog.lock().unwrap().notifications);
    wire.list_tools().unwrap();
    wire.list_tools().unwrap();
    assert_eq!(fixture.state.lists.load(Ordering::SeqCst), count + 3);

    let root = tempfile::tempdir().unwrap();
    let mut lib = Library::load(root.path()).unwrap();
    lib.add_mcp(
        "fixture",
        Transport::Http {
            url: format!("http://{}", fixture.addr),
        },
    )
    .unwrap();
    let server = lib.mcp.pop().unwrap();
    let make = |stage: &str| {
        Broker::new(
            root.path(),
            root.path(),
            Path::new(stage),
            stage,
            vec![server.clone()],
            true,
        )
    };
    let first = make("stage-a");
    let second = make("stage-b");
    let slot = first.lease(&server).unwrap();
    assert!(Arc::ptr_eq(&slot, &second.lease(&server).unwrap()));
    *slot.upstream.lock().unwrap() = Some(wire);
    drop((first, second));
    *slot.detached.lock().unwrap() = Instant::now() - Duration::from_secs(601);
    drop(slot);
    reap_pool();
    assert_eq!(stream.read(&mut [0; 1]).unwrap(), 0);
}

#[test]
fn http_without_push_lists_fresh_and_only_retries_discovery() {
    let fixture = Fixture::new(false);
    let mut wire = fixture.open();
    until(|| fixture.state.gets.load(Ordering::SeqCst) == 1);
    wire.list_tools().unwrap();
    wire.list_tools().unwrap();
    assert_eq!(fixture.state.lists.load(Ordering::SeqCst), 2);
    fixture.state.expire.store(true, Ordering::SeqCst);
    assert_eq!(wire.list_tools().unwrap()[0]["name"], "lookup");
    assert_eq!(fixture.state.sessions.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.state.lists.load(Ordering::SeqCst), 4);
    fixture.state.expire.store(true, Ordering::SeqCst);
    assert!(wire.call("tools/call", json!({}), CALL_TIME).is_err());
    assert_eq!(fixture.state.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.state.sessions.load(Ordering::SeqCst), 2);
}

#[test]
fn http_gateway_rechecks_revoked_tools_and_closes_push_when_disabled() {
    let fixture = Fixture::new(true);
    let root = tempfile::tempdir().unwrap();
    let transport = Transport::Http {
        url: format!("http://{}/mcp", fixture.addr),
    };
    let server = Library::update(root.path(), |lib| {
        lib.add_mcp("fixture", transport)?;
        Ok(lib.mcp.last().unwrap().clone())
    })
    .unwrap();
    let broker = Broker::new(
        root.path(),
        root.path(),
        Path::new("stage"),
        "conversation",
        vec![server.clone()],
        true,
    );
    let wire = fixture.open();
    let (_, mut stream) = fixture.stream();
    until(|| wire.tool_catalog.lock().unwrap().notifications);
    let slot = broker.lease(&server).unwrap();
    *slot.upstream.lock().unwrap() = Some(wire);
    let gate = crate::extensions::approval::Gate::with_broker(Some(broker)).unwrap();
    gate.begin(false);
    let client = gate.client();
    assert!(
        client
            .tools("fixture")
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "lookup")
    );
    fixture.state.revoked.store(true, Ordering::SeqCst);
    assert!(client.call("fixture", "lookup", &json!({})).is_err());
    assert_eq!(fixture.state.calls.load(Ordering::SeqCst), 0);
    Library::update(root.path(), |lib| {
        lib.mcp[0].on = false;
        Ok(())
    })
    .unwrap();
    assert_eq!(stream.read(&mut [0; 1]).unwrap(), 0);
    assert!(slot.retired.load(Ordering::Acquire));
    assert!(client.tools("fixture").is_err());
}

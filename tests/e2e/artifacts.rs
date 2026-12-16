use crate::common::*;
use crate::remote::{cut_relays, spoke_rpc, wait_host, FAKE_SSH};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn a_fifo_artifact_is_refused_without_holding_the_hub_store() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("document.fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let (_, project) = post(&h, &cookie, "/api/projects", r#"{"name":"P"}"#);
    let project_id = project["project"]["id"].as_str().unwrap();
    let body=serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"local","path":fifo},"group":"doc"}).to_string();
    let port = h.port;
    let owner = cookie.clone();
    let (send, receive) = std::sync::mpsc::channel();
    let request = std::thread::spawn(move || {
        let response = req(
            port,
            "POST",
            "/api/artifacts/attach",
            &format!("127.0.0.1:{port}"),
            Some(&owner),
            Some(&body),
        );
        send.send(response).ok();
    });
    let response = match receive.recv_timeout(Duration::from_secs(2)) {
        Ok(response) => response,
        Err(error) => {
            drop(h);
            panic!("FIFO blocked hub request: {error}")
        }
    };
    request.join().unwrap();
    assert_eq!(response.0, 400);
    assert!(response.2.contains("regular file"));
    assert_eq!(
        req(
            h.port,
            "GET",
            "/api/overview",
            &format!("127.0.0.1:{}", h.port),
            Some(&cookie),
            None
        )
        .0,
        200
    );
}

#[test]
fn owner_artifact_attach_and_reattach_reject_classification_from_a_retargeted_alias() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let doc = root.join("doc-a.md");
    let map = root.join("map-b.md");
    let alias = root.join("alias.md");
    std::fs::write(&doc, "# A generic document\n").unwrap();
    std::fs::write(&map, "# A map\nLabel: wayfinder:map\n").unwrap();
    symlink(&doc, &alias).unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &root.join("hub"),
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_ARTIFACT_CLASSIFY_ALIAS", alias.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    let project = get(&h, &cookie, "/api/overview")["workstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == ws)
        .unwrap()["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let scope = serde_json::json!({"kind":"project","id":project});
    let raced_attach = || {
        std::fs::remove_file(&alias).unwrap();
        symlink(&doc, &alias).unwrap();
        let entered = root.join("alias.md.classify-entered");
        let release = root.join("alias.md.classify-release");
        let _ = std::fs::remove_file(&entered);
        let _ = std::fs::remove_file(&release);
        std::thread::scope(|threads| {
            let attaching=threads.spawn(||post(&h,&cookie,"/api/artifacts/attach",
                &serde_json::json!({"scope":scope,"reference":{"kind":"file","host":"local","path":alias},"group":"doc","title":"Alias document"}).to_string()));
            wait_until(
                "classification canonicalization after identity resolution",
                || entered.exists(),
            );
            assert_eq!(std::fs::canonicalize(&alias).unwrap(), doc);
            std::fs::remove_file(&alias).unwrap();
            symlink(&map, &alias).unwrap();
            std::fs::write(&release, "classification may now read B").unwrap();
            let (status, reply) = attaching.join().unwrap();
            assert_eq!(
                status, 200,
                "attachment must survive a classification race: {reply}"
            );
            assert_eq!(
                reply["artifact"]["identity"]["path"],
                doc.to_str().unwrap(),
                "identity must have resolved to A before the alias changed"
            );
            reply["artifact"].clone()
        })
    };
    let first = raced_attach();
    let id = first["id"].as_str().unwrap();
    let (status, shared) = post(
        &h,
        &cookie,
        "/api/artifacts/attach",
        &serde_json::json!({"scope":{"kind":"workstream","id":ws},"artifact_id":id}).to_string(),
    );
    assert_eq!(status, 200);
    let attachment = get(&h, &cookie, "/api/artifacts")["artifact_data"]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["scope"] == scope)
        .unwrap()
        .clone();
    assert_eq!(
        post(
            &h,
            &cookie,
            &format!(
                "/api/attachments/{}/detach",
                attachment["id"].as_str().unwrap()
            ),
            &serde_json::json!({"revision":attachment["revision"]}).to_string()
        )
        .0,
        200
    );
    let reattached = raced_attach();
    assert_eq!(reattached["id"], first["id"]);
    let data = get(&h, &cookie, "/api/artifacts")["artifact_data"].clone();
    assert_eq!(data["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(
        data["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["active"] == true)
            .count(),
        2
    );
    let (status,matching) = post(&h,&cookie,"/api/artifacts/attach",&serde_json::json!({"scope":scope,"reference":{"kind":"file","host":"local","path":map},"group":"doc","title":"Actual map"}).to_string());
    assert_eq!(status, 200);
    assert_eq!(
        matching["artifact"]["classification"]["detected"]["artifact_type"],
        "map"
    );
    assert_eq!(
        matching["artifact"]["classification"]["detected"]["verified"],
        true
    );
    for (stage, artifact) in [
        ("initial owner attach", first),
        ("shared existing-ID attachment", shared["artifact"].clone()),
        ("owner reattach", reattached),
    ] {
        assert_eq!(
            artifact["classification"]["detected"]["artifact_type"], "doc",
            "{stage} used B's map type for document A"
        );
        assert_eq!(
            artifact["classification"]["detected"]["verified"], false,
            "{stage} falsely verified B's evidence for A"
        );
        assert_eq!(
            artifact["classification"]["detected"]["path"],
            doc.to_str().unwrap(),
            "{stage} retained mismatched source evidence"
        );
    }
}

#[test]
fn stalled_artifact_resolution_does_not_block_live_owner_requests() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let doc = root.join("stalled.md");
    std::fs::write(&doc, "fixture").unwrap();
    let shim = filesystem_fault_shim(dir.path());
    let h = start_with(
        &dir.path().join("hub"),
        "demo",
        &[
            (
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                shim.to_str().unwrap(),
            ),
            ("TEST_FS_STALL_PATH", doc.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let ws = workstream(&h, &cookie);
    std::thread::scope(|scope| {
        let attaching=scope.spawn(|| post(&h,&cookie,"/api/artifacts/attach",&serde_json::json!({
            "scope":{"kind":"workstream","id":ws},"reference":{"kind":"file","host":"local","path":doc},"title":"Doc"
        }).to_string()));
        wait_until("filesystem stall to begin", || {
            root.join("stalled.md.entered").exists()
        });
        let started = Instant::now();
        get(&h, &cookie, "/api/overview");
        let elapsed = started.elapsed();
        std::fs::write(root.join("stalled.md.release"), "release").unwrap();
        let (status, reply) = attaching.join().unwrap();
        assert_eq!(status, 200, "{reply}");
        assert!(
            elapsed < Duration::from_millis(500),
            "artifact path resolution blocked live requests for {elapsed:?}"
        );
    });
}

// ---- Owned local Markview sessions (R07) ----
// SYNTHETIC: a stand-in `markview` (python3) that mimics the observed command line,
// daemon launch, argv, `Review:` stdout and gate exit codes. The `real_markview_*`
// test below uses the installed binary instead and is labeled real.
const FAKE_MARKVIEW: &str = r##"#!/usr/bin/env python3
import os, socket, subprocess, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
def read(name):
    try:
        return open(os.path.join(HERE, name)).read().strip()
    except OSError:
        return ''
FLAGS = "--serve --annotate --daemon --review --annotations --recurse --port --no-open --gate"
if args[:1] == ['--help']:
    print("Usage: markview " + ("--serve --review --port" if read('mode') == 'old' else FLAGS))
    sys.exit(0)
port = int(args[args.index('--port') + 1]) if '--port' in args else 7878
target = args[-1]
if '--annotations' in args:
    print(read('annotations') or 'No open annotations in the reviewed collection.')
    sys.exit(0)
def outside():
    if os.path.isdir(target):
        root = os.path.realpath(target)
        for d, _, files in os.walk(target):
            for f in files:
                p = os.path.join(d, f)
                if os.path.islink(p) and not os.path.realpath(p).startswith(root + os.sep):
                    return 'served document resolves outside root: ' + os.path.relpath(p, target)
if '--daemon' in args:
    rest = [a for a in args if a != '--daemon']
    child = subprocess.Popen([sys.executable, os.path.abspath(__file__)] + rest, start_new_session=True,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(100):
        time.sleep(0.05)
        if child.poll() is not None:
            break
        try:
            socket.create_connection(('127.0.0.1', port), 0.2).close()
            print('markview: serving in background (pid %d) at http://localhost:%d' % (child.pid, port))
            sys.exit(0)
        except OSError:
            pass
    sys.stderr.write('markview: background server for port %d exited before it started serving\n' % port)
    sys.exit(1)
reason = outside()
if reason:
    open('.markview-serve-%d.log' % port, 'w').write('markview: ' + reason + '\n')
    sys.exit(1)
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(('127.0.0.1', port))
server.listen(8)
server.settimeout(0.1)
stop = time.time() + 180
while time.time() < stop:
    if '--review' in args:
        verdict = read('verdict')
        if verdict == 'approved':
            print('Review: approved (0 open comments in 0 documents)'); sys.stdout.flush(); sys.exit(0)
        if verdict == 'changes':
            print('Review: changes requested (1 open comment in 1 document)'); sys.stdout.flush(); sys.exit(2)
        if verdict == 'gate2':
            sys.exit(2)
        if verdict == 'none':
            sys.exit(1)
    try:
        conn, _ = server.accept()
        conn.recv(1024)
        conn.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok')
        conn.close()
    except OSError:
        pass
"##;

struct MarkviewFixture {
    dir: tempfile::TempDir,
}

impl MarkviewFixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("markview");
        std::fs::write(&bin, FAKE_MARKVIEW).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir }
    }
    fn bin(&self) -> String {
        self.dir
            .path()
            .join("markview")
            .to_string_lossy()
            .into_owned()
    }
    fn set(&self, name: &str, value: &str) {
        std::fs::write(self.dir.path().join(name), value).unwrap();
    }
}

fn markview_pid(state_dir: &std::path::Path, id: &serde_json::Value) -> u64 {
    let state = json(&std::fs::read_to_string(state_file(state_dir)).unwrap());
    state["artifact_data"]["markview"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == *id)
        .unwrap_or_else(|| panic!("no recorded session {id}"))["pid"]
        .as_u64()
        .unwrap()
}

/// Stops every Markview this test started, verifying PID start time and argv first, even
/// when an assertion failed. It never signals a process it cannot verify as its own.
struct SessionReaper(std::path::PathBuf);

impl Drop for SessionReaper {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(state_file(&self.0)) else {
            return;
        };
        let state = json(&text);
        for session in state["artifact_data"]["markview"]["sessions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Ok(session) =
                serde_json::from_value::<drover::artifacts::MarkviewSession>(session.clone())
            {
                if session.running() {
                    let _ = drover::artifacts::stop_markview_process(&session);
                }
            }
        }
    }
}

fn markview_port_open(port: u64) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port as u16)),
        Duration::from_millis(300),
    )
    .is_ok()
}

fn markview_args(pid: u64) -> String {
    let out = Command::new("ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Attach a local file or directory to a fresh project; returns (project, artifact).
fn attach_local(h: &Hub, cookie: &str, path: &std::path::Path) -> (String, String) {
    let (_, project) = post(h, cookie, "/api/projects", r#"{"name":"Markview"}"#);
    let project_id = project["project"]["id"].as_str().unwrap().to_string();
    let body = serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"local","path":path},"group":"doc"}).to_string();
    let (status, attached) = post(h, cookie, "/api/artifacts/attach", &body);
    assert_eq!(status, 200, "{attached}");
    let id = attached["artifact"]["id"].as_str().unwrap().to_string();
    (project_id, id)
}

fn open_markview(h: &Hub, cookie: &str, artifact: &str, review: bool) -> (u16, serde_json::Value) {
    post(
        h,
        cookie,
        &format!("/api/artifacts/{artifact}/markview"),
        &format!(r#"{{"review":{review}}}"#),
    )
}

fn markview_data(h: &Hub, cookie: &str) -> serde_json::Value {
    get(h, cookie, "/api/artifacts")["artifact_data"]["markview"].clone()
}

fn stop_markview(h: &Hub, cookie: &str, session: &str) -> (u16, serde_json::Value) {
    post(h, cookie, &format!("/api/markview/{session}/stop"), "{}")
}

#[test]
fn synthetic_markview_sessions_open_reuse_record_comments_and_stop_verified() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("design.md"), "# Design\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("design.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    let (port, pid) = (
        session["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &session["id"]),
    );
    assert_eq!(opened["reused"], false);
    assert_eq!(opened["url"], format!("http://127.0.0.1:{port}/"));
    assert_eq!(session["root"], docs.to_string_lossy().as_ref());
    assert_eq!(session["annotate"], true);
    assert!(
        docs.join(".markview").is_dir(),
        "Drover creates .markview at the root"
    );
    assert!(session["notice"]
        .as_str()
        .unwrap()
        .contains("never deletes"));
    assert!(markview_port_open(port));
    let args = markview_args(pid);
    assert!(
        args.contains("--serve") && args.contains("--annotate") && !args.contains("--recurse"),
        "{args}"
    );
    assert!(
        args.contains(docs.join("design.md").to_str().unwrap()),
        "{args}"
    );
    assert!(args.contains(&format!("--port {port}")), "{args}");
    // Reopen reuses the verified session.
    let (_, again) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(
        (
            again["reused"].clone(),
            serde_json::Value::from(markview_pid(dir.path(), &again["session"]["id"]))
        ),
        (true.into(), pid.into())
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Drover never reaches into Markview's own state or token.
    assert!(!serde_json::to_string(&markview_data(&h, &cookie))
        .unwrap()
        .to_lowercase()
        .contains("token"));
    let id = session["id"].as_str().unwrap();
    let (status, stopped) = stop_markview(&h, &cookie, id);
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the listener to close", Duration::from_secs(5), || {
        !markview_port_open(port)
    });
    assert_eq!(markview_args(pid), "", "the verified process is gone");
    let data = markview_data(&h, &cookie);
    assert_eq!(data["sessions"].as_array().map_or(0, Vec::len), 0);
    assert!(
        docs.join(".markview").is_dir(),
        "a created .markview is never deleted"
    );
    assert_eq!(
        data["created_dirs"][0],
        docs.to_string_lossy().as_ref(),
        "creation stays recorded"
    );
    // A reopen starts a new session and does not claim to have created the directory again.
    let (_, fresh) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(fresh["reused"], false);
    assert!(!fresh["session"]["notice"].as_str().unwrap_or("").is_empty());
    stop_markview(&h, &cookie, fresh["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_reports_actionable_source_dependency_and_boundary_failures() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let docs = base.join("docs");
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    std::fs::write(docs.join("sub/b.md"), "# B\n").unwrap();
    std::fs::create_dir_all(base.join("outside")).unwrap();
    std::fs::write(base.join("outside/secret.md"), "# S\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    // A collection: the attached directory is the root and opens recursively.
    let (project, collection) = attach_local(&h, &cookie, &docs);
    let (status, opened) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 200, "{opened}");
    assert!(
        markview_args(markview_pid(dir.path(), &opened["session"]["id"])).contains("--recurse")
    );
    assert_eq!(opened["session"]["collection"], true);
    stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
    // Markview's own refusal to follow a link out of the root is reported, not hidden.
    std::os::unix::fs::symlink(base.join("outside/secret.md"), docs.join("escape.md")).unwrap();
    let (status, refused) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("resolves outside root: escape.md"),
        "{refused}"
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    std::fs::remove_file(docs.join("escape.md")).unwrap();
    // Missing source.
    let (_, single) = {
        let body = serde_json::json!({"scope":{"kind":"project","id":project},"reference":{"kind":"file","host":"local","path":docs.join("a.md")},"group":"doc"}).to_string();
        let (_, v) = post(&h, &cookie, "/api/artifacts/attach", &body);
        (
            project.clone(),
            v["artifact"]["id"].as_str().unwrap().to_string(),
        )
    };
    std::fs::remove_file(docs.join("a.md")).unwrap();
    let (status, gone) = open_markview(&h, &cookie, &single, false);
    assert_eq!(status, 400);
    assert!(
        gone["error"].as_str().unwrap().contains("Source missing"),
        "{gone}"
    );
    assert!(gone["error"].as_str().unwrap().contains("detach"), "{gone}");
    // Changed source: the attached path becomes a link that leaves the root.
    std::os::unix::fs::symlink(base.join("outside/secret.md"), docs.join("a.md")).unwrap();
    let (status, changed) = open_markview(&h, &cookie, &single, false);
    assert_eq!(status, 400);
    assert!(
        changed["error"]
            .as_str()
            .unwrap()
            .contains("Source changed"),
        "{changed}"
    );
    // Missing and too-old Markview.
    tools.set("mode", "old");
    let (status, old) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400);
    assert!(
        old["error"]
            .as_str()
            .unwrap()
            .contains("Markview missing or too old"),
        "{old}"
    );
    std::fs::remove_file(tools.dir.path().join("markview")).unwrap();
    let (status, missing) = open_markview(&h, &cookie, &collection, false);
    assert_eq!(status, 400);
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("Markview missing or too old"),
        "{missing}"
    );
    // Remote hosts and URLs are not opened here.
    let body = serde_json::json!({"scope":{"kind":"project","id":project},"reference":{"kind":"url","url":"https://example.test/x.md"},"group":"link"}).to_string();
    let (_, url) = post(&h, &cookie, "/api/artifacts/attach", &body);
    let (status, refused) =
        open_markview(&h, &cookie, url["artifact"]["id"].as_str().unwrap(), false);
    assert_eq!(status, 400);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("URL artifacts keep their links"),
        "{refused}"
    );
}

#[test]
fn synthetic_markview_falls_back_to_a_read_only_session_and_says_so() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let locked = ReadOnlyDirectory::new(&docs);
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    assert_eq!(
        (session["read_only"].clone(), session["annotate"].clone()),
        (true.into(), false.into())
    );
    assert!(
        session["notice"]
            .as_str()
            .unwrap()
            .contains("Read-only session"),
        "{opened}"
    );
    let args = markview_args(markview_pid(dir.path(), &session["id"]));
    assert!(
        args.contains("--serve") && !args.contains("--annotate"),
        "{args}"
    );
    assert!(!docs.join(".markview").exists());
    assert_eq!(
        markview_data(&h, &cookie)["created_dirs"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    // A review needs to save comments, so it refuses instead of silently losing them.
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 400);
    assert!(
        review["error"]
            .as_str()
            .unwrap()
            .contains("Review needs to save comments"),
        "{review}"
    );
    stop_markview(&h, &cookie, session["id"].as_str().unwrap());
    drop(locked);
}

#[test]
fn synthetic_markview_idle_sessions_stop_and_reopen() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    // The 30-minute default is overridden only so the sweep can be observed.
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (_, opened) = open_markview(&h, &cookie, &artifact, false);
    let (port, pid) = (
        opened["session"]["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &opened["session"]["id"]),
    );
    wait_for_state(
        "the idle sweep to stop the session",
        Duration::from_secs(20),
        || {
            !markview_port_open(port)
                && markview_data(&h, &cookie)["sessions"]
                    .as_array()
                    .is_none_or(|s| s.is_empty())
        },
    );
    assert_eq!(markview_args(pid), "");
    let (status, reopened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{reopened}");
    assert_eq!(reopened["reused"], false);
    stop_markview(&h, &cookie, reopened["session"]["id"].as_str().unwrap());
    assert_eq!(MARKVIEW_IDLE_DEFAULT_MINUTES, 30);
}

const MARKVIEW_IDLE_DEFAULT_MINUTES: u64 = drover::artifacts::MARKVIEW_IDLE_MS / 60_000;

#[test]
fn synthetic_markview_review_verdicts_use_stdout_then_exit_code_then_annotations() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    tools.set("annotations", "a.md:3 please fix this");
    for (control, outcome, source) in [
        ("approved", "approved", "review_stdout"),
        ("changes", "changes_requested", "review_stdout"),
        ("gate2", "changes_requested", "exit_code"),
        ("none", "no_verdict", "annotations"),
    ] {
        tools.set("verdict", "");
        let (status, opened) = open_markview(&h, &cookie, &artifact, true);
        assert_eq!(status, 200, "{opened}");
        let session = &opened["session"];
        assert_eq!(session["kind"], "review");
        let args = markview_args(markview_pid(dir.path(), &session["id"]));
        assert!(
            args.contains("--review") && args.contains("--gate") && args.contains("--no-open"),
            "{args}"
        );
        let id = session["id"].as_str().unwrap().to_string();
        tools.set("verdict", control);
        wait_for_state("the review verdict", Duration::from_secs(15), || {
            markview_data(&h, &cookie)["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
        });
        let data = markview_data(&h, &cookie);
        let finished = data["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id.as_str())
            .unwrap();
        assert_eq!(
            (
                finished["verdict"]["outcome"].as_str(),
                finished["verdict"]["source"].as_str()
            ),
            (Some(outcome), Some(source)),
            "{control}"
        );
        assert!(finished["ended_ms"].is_u64());
        if control == "none" {
            assert!(finished["verdict"]["detail"]
                .as_str()
                .unwrap()
                .contains("please fix this"));
        }
    }
}

// REAL: the installed `markview` binary, real processes and loopback HTTP. Skips (printing why)
// when Markview is not installed. It never touches the owner's Markview sessions or ports.
#[test]
fn real_markview_serves_a_collection_with_a_drover_owned_comment_store_and_stops_it() {
    let Some(bin) = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|p| p.join("markview"))
            .find(|p| p.is_file())
    }) else {
        eprintln!("SKIPPED real Markview proof: markview is not on PATH");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(docs.join("sub")).unwrap();
    std::fs::write(docs.join("a.md"), "# Real A\n").unwrap();
    std::fs::write(docs.join("sub/b.md"), "# Real B\n").unwrap();
    // Real Markview gets a throwaway HOME so it can never touch the owner's state.
    let home = work.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", bin.to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs);
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let (port, pid) = (
        opened["session"]["port"].as_u64().unwrap(),
        markview_pid(dir.path(), &opened["session"]["id"]),
    );
    // Markview has no bind flag; verify what it actually listens on (lsof when present).
    if let Ok(out) = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output()
    {
        let listing = String::from_utf8_lossy(&out.stdout).to_string();
        if !listing.is_empty() {
            assert!(
                listing.contains(&format!("127.0.0.1:{port}"))
                    && !listing.contains(&format!("*:{port}")),
                "real Markview must listen on loopback only: {listing}"
            );
        }
    }
    assert!(drover::artifacts::listener_is_loopback_only(port as u16));
    let (code, _, page) = req(
        port as u16,
        "GET",
        "/sub/b.md",
        &format!("127.0.0.1:{port}"),
        None,
        None,
    );
    assert_eq!(code, 200);
    assert!(
        page.contains("Real B"),
        "real Markview served the nested document"
    );
    let args = markview_args(pid);
    assert!(
        args.contains("--serve") && args.contains("--recurse") && args.contains("--annotate"),
        "{args}"
    );
    assert!(docs.join(".markview").is_dir());
    let (_, again) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(again["reused"], true);
    let (status, stopped) = stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the real listener to close", Duration::from_secs(5), || {
        !markview_port_open(port)
    });
    assert_eq!(markview_args(pid), "");
    assert!(docs.join(".markview").is_dir());
    // A real `--review --gate`: submit the verdict through Markview's own page protocol.
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{review}");
    let (port, id) = (
        review["session"]["port"].as_u64().unwrap(),
        review["session"]["id"].as_str().unwrap().to_string(),
    );
    let host = format!("127.0.0.1:{port}");
    let (_, _, page) = req(port as u16, "GET", "/a.md", &host, None, None);
    let between = |text: &str, start: &str, end: &str| {
        let from = text
            .find(start)
            .unwrap_or_else(|| panic!("no {start} in page"))
            + start.len();
        text[from..from + text[from..].find(end).unwrap()].to_string()
    };
    let token = between(&page, "token = \"", "\"");
    let source = between(&page, "data-source-revision=\"", "\"");
    let (_, _, summary) = req(port as u16, "GET", "/_markview/review", &host, None, None);
    let revision = json(&summary)["review_revision"]
        .as_str()
        .unwrap()
        .to_string();
    let form = format!(
        "op=finish&verdict=approved&review_revision={revision}&doc=/a.md&source_revision={source}"
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port as u16)).unwrap();
    write!(stream, "POST /_markview/review HTTP/1.1\r\nHost: {host}\r\nX-Markview-Token: {token}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{form}", form.len()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    assert!(reply.contains("200"), "{reply}");
    wait_for_state("the real review verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
    });
    let finished = markview_data(&h, &cookie)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(
        (
            finished["verdict"]["outcome"].as_str(),
            finished["verdict"]["source"].as_str()
        ),
        (Some("approved"), Some("review_stdout"))
    );
}

#[test]
fn synthetic_markview_never_idle_stops_a_review_that_is_still_waiting() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{opened}");
    let (port, id) = (
        opened["session"]["port"].as_u64().unwrap(),
        opened["session"]["id"].as_str().unwrap().to_string(),
    );
    std::thread::sleep(Duration::from_secs(12));
    assert!(
        markview_port_open(port),
        "a review waiting for a person survives the idle timeout"
    );
    tools.set("verdict", "approved");
    wait_for_state("the verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"]["outcome"] == "approved")
    });
}

#[test]
fn synthetic_markview_concurrent_opens_share_one_session() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let port = h.port;
    let results: Vec<_> = (0..2)
        .map(|_| {
            let (cookie, artifact) = (cookie.clone(), artifact.clone());
            std::thread::spawn(move || {
                let host = format!("127.0.0.1:{port}");
                let (status, _, body) = req(
                    port,
                    "POST",
                    &format!("/api/artifacts/{artifact}/markview"),
                    &host,
                    Some(&cookie),
                    Some(r#"{"review":false}"#),
                );
                (status, json(&body))
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect();
    assert!(results.iter().all(|r| r.0 == 200), "{results:?}");
    assert_eq!(results[0].1["session"]["id"], results[1].1["session"]["id"]);
    let sessions = markview_data(&h, &cookie)["sessions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sessions.len(), 1);
    stop_markview(&h, &cookie, sessions[0]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_refuses_broad_roots_bad_bodies_and_hides_internals() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let home = base.join("home");
    std::fs::create_dir_all(home.join("notes")).unwrap();
    std::fs::write(home.join("README.md"), "# home\n").unwrap();
    std::fs::write(home.join("notes/a.md"), "# a\n").unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("HOME", home.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, readme) = attach_local(&h, &cookie, &home.join("README.md"));
    let (status, refused) = open_markview(&h, &cookie, &readme, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Choose a narrower folder"),
        "{refused}"
    );
    let (_, notes) = attach_local(&h, &cookie, &home.join("notes/a.md"));
    for body in ["{", r#"{"review":true,"extra":1}"#, r#"{"review":"yes"}"#] {
        let (status, _, reply) = req(
            h.port,
            "POST",
            &format!("/api/artifacts/{notes}/markview"),
            &format!("127.0.0.1:{}", h.port),
            Some(&cookie),
            Some(body),
        );
        assert_eq!(status, 400, "{body}: {reply}");
    }
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        0
    );
    let (status, opened) = open_markview(&h, &cookie, &notes, false);
    assert_eq!(status, 200, "{opened}");
    let shown = serde_json::to_string(&markview_data(&h, &cookie)).unwrap() + &opened.to_string();
    assert!(
        !shown.contains(dir.path().to_str().unwrap()),
        "no state-directory path: {shown}"
    );
    assert_eq!(opened["session"]["pid"], 0, "the PID stays server-side");
    stop_markview(&h, &cookie, opened["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_a_serve_open_leaves_a_waiting_review_alone_and_the_reverse() {
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let h = start_with(dir.path(), "demo", &[("DROVER_MARKVIEW_BIN", &tools.bin())]);
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, review) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(status, 200, "{review}");
    let review_port = review["session"]["port"].as_u64().unwrap();
    let (status, serve) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{serve}");
    assert!(
        markview_port_open(review_port),
        "a serve open must not stop a waiting review"
    );
    let serve_port = serve["session"]["port"].as_u64().unwrap();
    assert_ne!(review_port, serve_port);
    // The reverse: a second review open reuses the waiting review and leaves the serve alone.
    let (_, again) = open_markview(&h, &cookie, &artifact, true);
    assert_eq!(again["session"]["id"], review["session"]["id"]);
    assert!(
        markview_port_open(serve_port),
        "a review open must not stop a live serve session"
    );
    tools.set("verdict", "approved");
    wait_for_state("the verdict", Duration::from_secs(15), || {
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == review["session"]["id"] && s["verdict"]["outcome"] == "approved")
    });
    stop_markview(&h, &cookie, serve["session"]["id"].as_str().unwrap());
}

#[test]
fn synthetic_markview_a_failed_stop_keeps_the_record_and_retries() {
    use std::os::unix::fs::PermissionsExt;
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let docs = std::fs::canonicalize(work.path()).unwrap().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    // A `ps` stub that fails while a control file exists and otherwise runs the real one.
    let ps = tools.dir.path().join("ps");
    std::fs::write(
        &ps,
        format!(
            "#!/bin/sh\n[ -e '{0}/psfail' ] && exit 3\nexec /bin/ps \"$@\"\n",
            tools.dir.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o755)).unwrap();
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_PS_BIN", ps.to_str().unwrap()),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, opened) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 200, "{opened}");
    let port = opened["session"]["port"].as_u64().unwrap();
    tools.set("psfail", "");
    std::thread::sleep(Duration::from_secs(12));
    assert!(
        markview_port_open(port),
        "the idle sweep cannot verify, so it must not forget the process"
    );
    assert_eq!(
        markview_data(&h, &cookie)["sessions"]
            .as_array()
            .map_or(0, Vec::len),
        1
    );
    std::fs::remove_file(tools.dir.path().join("psfail")).unwrap();
    wait_for_state("the retry to stop it", Duration::from_secs(20), || {
        !markview_port_open(port)
            && markview_data(&h, &cookie)["sessions"]
                .as_array()
                .is_none_or(|s| s.is_empty())
    });
}

#[test]
fn synthetic_markview_refuses_a_root_holding_an_aliased_token_file() {
    use std::os::unix::fs::PermissionsExt;
    let tools = MarkviewFixture::new();
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let _reaper = SessionReaper(dir.path().to_path_buf());
    let base = std::fs::canonicalize(work.path()).unwrap();
    let docs = base.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    std::fs::write(docs.join("tokens.json"), "{}").unwrap();
    std::fs::set_permissions(
        docs.join("tokens.json"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    std::os::unix::fs::symlink(&docs, base.join("alias")).unwrap();
    let alias_tokens = base.join("alias/tokens.json");
    let h = start_with(
        dir.path(),
        "demo",
        &[
            ("DROVER_MARKVIEW_BIN", &tools.bin()),
            ("DROVER_GITHUB_TOKENS_FILE", alias_tokens.to_str().unwrap()),
        ],
    );
    let cookie = login(&h);
    let (_, artifact) = attach_local(&h, &cookie, &docs.join("a.md"));
    let (status, refused) = open_markview(&h, &cookie, &artifact, false);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Choose a narrower folder"),
        "{refused}"
    );
}

// ---- Remote Markview sessions through a same-port forward (R07, ticket 24) ----
// SYNTHETIC: the "remote" spoke is a real `drover spoke` process on this machine reached
// through the fake ssh relay, with the stand-in `markview` above. Both "ends" share one
// loopback, so the forward is a stand-in too: a wrapper `ssh` that records every `-L`
// invocation and sleeps instead of tunnelling. No real ssh forward is ever started, and no
// real host is used. The real remote proof is owner-run; see docs/artifacts.md.
const FAKE_FORWARD_SSH: &str = r##"#!/usr/bin/env python3
import os, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
if '-L' in args:
    open(os.path.join(HERE, 'forward.log'), 'a').write(' '.join(args) + '\n')
    if os.path.exists(os.path.join(HERE, 'forward-fails')):
        sys.stderr.write('bind [127.0.0.1]: Address already in use\n')
        sys.exit(255)
    end = time.time() + 600
    while time.time() < end:
        time.sleep(0.2)
    sys.exit(0)
os.execv(sys.argv[0] + '.relay', [sys.argv[0] + '.relay'] + args)
"##;

struct MarkviewRemote {
    _tools: MarkviewFixture,
    wrapper: std::path::PathBuf,
    // Declared before the hub and spoke so any leftover Markview or forward is stopped first.
    _reaper: RemoteSessionReaper,
    hub: Hub,
    cookie: String,
    dir: tempfile::TempDir,
    hub_dir: std::path::PathBuf,
    hub_args: Vec<String>,
    spoke: Spoke,
}

impl MarkviewRemote {
    fn new(spoke_env: &[(&str, &str)], hub_env: &[(&str, &str)]) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let tools = MarkviewFixture::new();
        let dir = tempfile::tempdir().unwrap();
        let p = std::fs::canonicalize(dir.path()).unwrap();
        let bin = p.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let wrapper = bin.join("ssh");
        std::fs::write(&wrapper, FAKE_FORWARD_SSH).unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(FAKE_SSH, bin.join("ssh.relay")).unwrap();
        let tools_bin = tools.bin();
        let mut env = vec![("DROVER_MARKVIEW_BIN", tools_bin.as_str())];
        env.extend_from_slice(spoke_env);
        let spoke = start_spoke(&p.join("spoke"), &env);
        let (down, pids) = (p.join("ssh-down"), p.join("ssh-pids"));
        let mut hub_env = hub_env.to_vec();
        hub_env.push(("FAKE_HERDR_LOG", "/dev/null"));
        hub_env.push(("FAKE_SSH_DOWN", down.to_str().unwrap()));
        hub_env.push(("FAKE_SSH_PIDFILE", pids.to_str().unwrap()));
        let extra: Vec<String> = [
            "--host",
            "linux=fakehost",
            "--ssh-bin",
            wrapper.to_str().unwrap(),
            "--remote-drover",
            env!("CARGO_BIN_EXE_drover"),
            "--spoke-socket",
            spoke.socket.to_str().unwrap(),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        std::fs::create_dir_all(p.join("hub")).unwrap();
        let hub = start_args(&p.join("hub"), "demo", FAKE_HERDR, &hub_env, &extra);
        let hub_args = extra.clone();
        let cookie = login(&hub);
        wait_host(&hub, &cookie, "the host to connect", |h| {
            h["state"] == "connected" && h["spoke_id"].is_string()
        });
        Self {
            _reaper: RemoteSessionReaper(p.join("hub")),
            _tools: tools,
            wrapper,
            hub,
            cookie,
            hub_dir: p.join("hub"),
            hub_args,
            dir,
            spoke,
        }
    }
    /// Stop the hub and start another on the same state with different environment.
    fn restart_hub(&mut self, hub_env: &[(&str, &str)]) {
        self.hub.child.kill().ok();
        self.hub.child.wait().ok();
        let mut env = hub_env.to_vec();
        env.push(("FAKE_HERDR_LOG", "/dev/null"));
        self.hub = start_args(&self.hub_dir, "demo", FAKE_HERDR, &env, &self.hub_args);
        self.cookie = login(&self.hub);
        wait_host(&self.hub, &self.cookie, "the host to connect", |h| {
            h["state"] == "connected" && h["spoke_id"].is_string()
        });
    }
    fn docs(&self, name: &str) -> std::path::PathBuf {
        let docs = std::fs::canonicalize(self.dir.path())
            .unwrap()
            .join("remote-work")
            .join(name);
        std::fs::create_dir_all(&docs).unwrap();
        docs
    }
    fn forwards(&self) -> Vec<String> {
        std::fs::read_to_string(self.wrapper.with_file_name("forward.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
    /// Attach a file on the remote host `linux`; returns its artifact id.
    fn attach(&self, path: &std::path::Path) -> String {
        let (_, project) = post(
            &self.hub,
            &self.cookie,
            "/api/projects",
            r#"{"name":"Remote Markview"}"#,
        );
        let project_id = project["project"]["id"].as_str().unwrap().to_string();
        let body = serde_json::json!({"scope":{"kind":"project","id":project_id},"reference":{"kind":"file","host":"linux","path":path},"group":"doc"}).to_string();
        let (status, attached) = post(&self.hub, &self.cookie, "/api/artifacts/attach", &body);
        assert_eq!(status, 200, "{attached}");
        attached["artifact"]["id"].as_str().unwrap().to_string()
    }
    fn open(&self, artifact: &str, review: bool) -> (u16, serde_json::Value) {
        open_markview(&self.hub, &self.cookie, artifact, review)
    }
    fn sessions(&self) -> serde_json::Value {
        markview_data(&self.hub, &self.cookie)["sessions"].clone()
    }
}

/// Stops every remote Markview and forward a test started, verifying identity first. The
/// "remote" is this machine, so the recorded PID is checked as if local; the hub itself never does.
struct RemoteSessionReaper(std::path::PathBuf);

impl Drop for RemoteSessionReaper {
    fn drop(&mut self) {
        let Ok(text) = std::fs::read_to_string(state_file(&self.0)) else {
            return;
        };
        for session in json(&text)["artifact_data"]["markview"]["sessions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Ok(mut session) =
                serde_json::from_value::<drover::artifacts::MarkviewSession>(session.clone())
            else {
                continue;
            };
            if let Some(forward) = &session.forward {
                let _ = drover::artifacts::stop_forward(forward);
            }
            if session.running() {
                session.host = "local".into();
                let _ = drover::artifacts::stop_markview_process(&session);
            }
        }
    }
}

fn process_listing(pid: u64) -> String {
    markview_args(pid)
}

fn recorded_session(hub_dir: &std::path::Path, id: &str) -> drover::artifacts::MarkviewSession {
    let state = json(&std::fs::read_to_string(state_file(hub_dir)).unwrap());
    let session = state["artifact_data"]["markview"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("no recorded session {id}"))
        .clone();
    serde_json::from_value(session).unwrap()
}

#[test]
fn synthetic_remote_markview_without_a_declared_browser_shows_the_exact_ssh_command() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("plain");
    std::fs::write(docs.join("design.md"), "# Design\n").unwrap();
    let artifact = r.attach(&docs.join("design.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let session = &opened["session"];
    let port = session["port"].as_u64().unwrap();
    assert_eq!(session["host"], "linux");
    assert_eq!(session["root"], docs.to_string_lossy().as_ref());
    assert_eq!(session["forward"]["state"], "command");
    assert_eq!(
        session["forward"]["command"],
        format!("ssh -N -L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost")
    );
    assert!(session["forward"]["detail"]
        .as_str()
        .unwrap()
        .contains("read-only page"));
    assert_eq!(opened["url"], format!("http://127.0.0.1:{port}/"));
    assert!(
        r.forwards().is_empty(),
        "the hub must not start a forward unless the owner declared the browser is on the hub: {:?}",
        r.forwards()
    );
    // The spoke, not the hub, owns the process: the owner view hides PIDs and ssh internals.
    assert_eq!(session["pid"], 0);
    assert!(session["forward"]["pid"] == 0 && session["forward"]["args"] == serde_json::json!([]));
    assert!(markview_port_open(port));
    assert!(docs.join(".markview").is_dir());
    let key = format!("linux:{}", docs.display());
    assert!(markview_data(&r.hub, &r.cookie)["created_dirs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == key.as_str()));
    let id = session["id"].as_str().unwrap().to_string();
    let recorded = recorded_session(&r.hub_dir, &id);
    let args = process_listing(recorded.pid as u64);
    assert!(
        args.contains("--serve")
            && args.contains("--annotate")
            && args.contains(&format!("--port {port}")),
        "{args}"
    );
    // Reopening reuses the verified remote session.
    let (_, again) = r.open(&artifact, false);
    assert_eq!(again["reused"], true, "{again}");
    assert_eq!(again["session"]["id"], id.as_str());
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    assert!(!markview_port_open(port));
    assert_eq!(process_listing(recorded.pid as u64), "");
    assert!(docs.join(".markview").is_dir(), "never deleted");
    assert!(r.sessions().as_array().unwrap().is_empty());
}

/// The remote-shares-loopback seam tells the stand-in remote Markview and the hub's forward
/// apart by listing listener PIDs, which needs `lsof`; tests that rely on it skip without it.
fn lsof_available() -> bool {
    Command::new("lsof").arg("-v").output().is_ok()
}

#[test]
fn synthetic_remote_markview_starts_a_hub_forward_only_when_the_browser_is_declared_on_the_hub() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("hub");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    assert_eq!(opened["session"]["forward"]["state"], "running");
    let forward = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert!(forward.pid > 0 && forward.process.is_some());
    let expected = format!("-L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost");
    let listing = process_listing(forward.pid as u64);
    assert!(
        listing.contains("-N")
            && listing.contains(&expected)
            && listing.contains("ExitOnForwardFailure=yes"),
        "{listing}"
    );
    assert_eq!(r.forwards().len(), 1, "{:?}", r.forwards());
    // Reuse keeps the same verified forward instead of starting another.
    let (_, again) = r.open(&artifact, false);
    assert_eq!(again["reused"], true);
    assert_eq!(r.forwards().len(), 1);
    assert_eq!(
        recorded_session(&r.hub_dir, &id).forward.unwrap().pid,
        forward.pid
    );
    // A stop ends the remote session and only Drover's own forward.
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward.pid as u64).is_empty()
    });
    assert!(!markview_port_open(port));
}

#[test]
fn synthetic_remote_markview_forward_loss_is_rebuilt_and_a_foreign_process_is_never_signaled() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("loss");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let first = recorded_session(&r.hub_dir, &id).forward.unwrap();
    // Kill the forward as a network drop would; the next open rebuilds it.
    stop_forward_for_test(&first);
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(first.pid as u64).is_empty()
    });
    let (status, again) = r.open(&artifact, false);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["reused"], true);
    let second = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert_ne!(second.pid, first.pid);
    assert_eq!(r.forwards().len(), 2);
    // Corrupt the recorded identity so it names a process Drover did not start: a stop must
    // refuse to signal it and say so.
    let mut foreign = Command::new("sleep").arg("30").spawn().unwrap();
    let stopped_first = {
        let mut f = second.clone();
        f.pid = foreign.id();
        drover::artifacts::stop_forward(&f)
    };
    assert!(
        stopped_first.is_err(),
        "a process that is not the recorded forward must not be signaled"
    );
    assert!(
        foreign.try_wait().unwrap().is_none(),
        "foreign process was signaled"
    );
    let _ = foreign.kill();
    let _ = foreign.wait();
    stop_markview(&r.hub, &r.cookie, &id);
}

fn stop_forward_for_test(forward: &drover::artifacts::MarkviewForward) {
    drover::artifacts::stop_forward(forward).expect("stop the test's own forward");
}

#[test]
fn synthetic_remote_markview_port_mismatch_is_a_read_only_page_failure_state() {
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    std::fs::write(r.wrapper.with_file_name("forward-fails"), "").unwrap();
    let docs = r.docs("mismatch");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    let forward = &opened["session"]["forward"];
    assert_eq!(forward["state"], "port_mismatch", "{opened}");
    assert!(forward["detail"]
        .as_str()
        .unwrap()
        .starts_with("Read-only page"));
    let port = opened["session"]["port"].as_u64().unwrap();
    assert_eq!(
        forward["command"],
        format!("ssh -N -L 127.0.0.1:{port}:127.0.0.1:{port} -- fakehost")
    );
    assert_eq!(forward["pid"], 0);
    // The session stays recorded so the owner can stop it; no forward process is left.
    let id = opened["session"]["id"].as_str().unwrap();
    assert!(r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == id));
    assert_eq!(stop_markview(&r.hub, &r.cookie, id).0, 200);
}

#[test]
fn synthetic_remote_markview_idle_stop_ends_the_session_and_its_forward() {
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_MARKVIEW_IDLE_SECS", "1"),
        ],
    );
    let docs = r.docs("idle");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    let recorded = recorded_session(&r.hub_dir, &id);
    let (pid, forward_pid) = (recorded.pid as u64, recorded.forward.unwrap().pid as u64);
    wait_for_state("the idle sweep", Duration::from_secs(25), || {
        r.sessions().as_array().unwrap().is_empty()
    });
    assert!(!markview_port_open(port));
    assert_eq!(process_listing(pid), "");
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward_pid).is_empty()
    });
    let (status, reopened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{reopened}");
    assert_eq!(reopened["reused"], false);
    stop_markview(
        &r.hub,
        &r.cookie,
        reopened["session"]["id"].as_str().unwrap(),
    );
}

#[test]
fn synthetic_remote_markview_review_verdict_comes_from_the_spoke() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("review");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    r._tools.set("verdict", "");
    let (status, opened) = r.open(&artifact, true);
    assert_eq!(status, 200, "{opened}");
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(opened["session"]["kind"], "review");
    let args = process_listing(recorded_session(&r.hub_dir, &id).pid as u64);
    assert!(
        args.contains("--review") && args.contains("--gate"),
        "{args}"
    );
    r._tools.set("verdict", "changes");
    wait_for_state("the review verdict", Duration::from_secs(20), || {
        r.sessions()
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["verdict"].is_object())
    });
    let finished = r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(finished["verdict"]["outcome"], "changes_requested");
    assert_eq!(finished["verdict"]["source"], "review_stdout");
    assert!(finished["ended_ms"].is_u64());
}

#[test]
fn synthetic_remote_markview_refuses_roots_by_the_remote_hosts_own_home() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    std::fs::create_dir_all(home_path.join(".ssh")).unwrap();
    std::fs::create_dir_all(home_path.join("project")).unwrap();
    std::fs::write(home_path.join("loose.md"), "# loose\n").unwrap();
    std::fs::write(home_path.join(".ssh/notes.md"), "# keys\n").unwrap();
    std::fs::write(home_path.join("project/ok.md"), "# ok\n").unwrap();
    let r = MarkviewRemote::new(&[("HOME", home_path.to_str().unwrap())], &[]);
    for (path, why) in [
        (home_path.join("loose.md"), "home directory"),
        (home_path.join(".ssh/notes.md"), "credentials"),
    ] {
        let artifact = r.attach(&path);
        let (status, refused) = r.open(&artifact, false);
        assert_eq!(status, 400, "{path:?}: {refused}");
        let error = refused["error"].as_str().unwrap();
        assert!(
            error.contains("Choose a narrower folder") && error.contains(why),
            "{path:?}: {error}"
        );
    }
    assert!(!home_path.join(".markview").exists());
    // The hub's HOME is irrelevant: a root fine by the remote's own HOME opens.
    let artifact = r.attach(&home_path.join("project/ok.md"));
    let (status, opened) = r.open(&artifact, false);
    assert_eq!(status, 200, "{opened}");
    stop_markview(&r.hub, &r.cookie, opened["session"]["id"].as_str().unwrap());
    assert!(r.sessions().as_array().unwrap().is_empty());
}

#[test]
fn synthetic_remote_markview_reports_actionable_failures() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("fail");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    // Missing source on the remote host.
    let gone = r.attach(&docs.join("nope.md"));
    let (status, missing) = r.open(&gone, false);
    assert_eq!(status, 400, "{missing}");
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("Source missing"),
        "{missing}"
    );
    // Markview too old on the remote host.
    r._tools.set("mode", "old");
    let (status, old) = r.open(&artifact, false);
    assert_eq!(status, 400, "{old}");
    assert!(
        old["error"]
            .as_str()
            .unwrap()
            .contains("missing or too old"),
        "{old}"
    );
    r._tools.set("mode", "");
    // A port already used on the source host is refused by the spoke with its own kind.
    let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let reply = spoke_rpc(
        &r.spoke,
        serde_json::json!({"op":"markview_open","path":docs.join("a.md"),"review":false,"port":port,"session_id":"mv_abc123"}),
    );
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["kind"], "port_in_use", "{reply}");
    drop(taken);
    // An unknown or forged session is never checked or signaled by the spoke.
    let reply = spoke_rpc(
        &r.spoke,
        serde_json::json!({"op":"markview_stop","session":{"id":"nope","artifact_id":"","kind":"serve","root":"/","target":"/","collection":false,"annotate":true,"read_only":false,"port":1,"pid":1,"started_ms":0,"last_used_ms":0}}),
    );
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["kind"], "bad_request", "{reply}");
}

#[test]
fn synthetic_remote_markview_reopen_without_the_declaration_stops_the_old_forward_it_owns() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let mut r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("orphan");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let first = recorded_session(&r.hub_dir, &id).forward.unwrap();
    assert!(first.pid > 0);
    // The owner drops the declaration and restarts the hub; the session is reused.
    r.restart_hub(&[]);
    let (status, again) = r.open(&artifact, false);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["reused"], true);
    // The running ssh -L must not be orphaned: it is stopped through its recorded
    // identity before the record is replaced by the command note.
    wait_for_state("the old forward to exit", Duration::from_secs(5), || {
        process_listing(first.pid as u64).is_empty()
    });
    assert_eq!(again["session"]["forward"]["state"], "command");
    assert_eq!(recorded_session(&r.hub_dir, &id).forward.unwrap().pid, 0);
    stop_markview(&r.hub, &r.cookie, &id);
}

#[test]
fn synthetic_remote_markview_a_forward_lost_after_open_is_shown_without_a_reopen() {
    if !lsof_available() {
        eprintln!("SKIPPED: lsof is not available");
        return;
    }
    let r = MarkviewRemote::new(
        &[],
        &[
            ("DROVER_BROWSER_ON_HUB", "1"),
            ("DROVER_TEST_REMOTE_SHARES_LOOPBACK", "1"),
        ],
    );
    let docs = r.docs("lost");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let forward = recorded_session(&r.hub_dir, &id).forward.unwrap();
    stop_forward_for_test(&forward);
    wait_for_state("the forward to exit", Duration::from_secs(5), || {
        process_listing(forward.pid as u64).is_empty()
    });
    wait_for_state("the loss to be shown", Duration::from_secs(20), || {
        r.sessions()
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id.as_str() && s["forward"]["state"] == "failed")
    });
    let shown = r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap()
        .clone();
    assert!(shown["forward"]["detail"]
        .as_str()
        .unwrap()
        .contains("Forward lost"));
    assert!(shown["forward"]["command"]
        .as_str()
        .unwrap()
        .starts_with("ssh -N -L"));
    // The session stays recorded and is not restarted silently.
    assert!(shown["ended_ms"].is_null());
    assert_eq!(r.forwards().len(), 1);
    stop_markview(&r.hub, &r.cookie, &id);
}

#[test]
fn synthetic_remote_markview_stop_with_the_spoke_offline_keeps_the_record_and_retries() {
    let r = MarkviewRemote::new(&[], &[]);
    let docs = r.docs("offline");
    std::fs::write(docs.join("a.md"), "# A\n").unwrap();
    let artifact = r.attach(&docs.join("a.md"));
    let (_, opened) = r.open(&artifact, false);
    let id = opened["session"]["id"].as_str().unwrap().to_string();
    let port = opened["session"]["port"].as_u64().unwrap();
    let (down, pids) = (r.dir.path().join("ssh-down"), r.dir.path().join("ssh-pids"));
    std::fs::write(&down, "").unwrap();
    cut_relays(&pids);
    let (status, refused) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("not reachable"),
        "{refused}"
    );
    // Nothing was signaled or forgotten: the record and the process remain.
    assert!(r
        .sessions()
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == id.as_str() && s["ended_ms"].is_null()));
    assert!(markview_port_open(port));
    std::fs::remove_file(&down).unwrap();
    wait_host(&r.hub, &r.cookie, "the host to reconnect", |h| {
        h["state"] == "connected"
    });
    let (status, stopped) = stop_markview(&r.hub, &r.cookie, &id);
    assert_eq!(status, 200, "{stopped}");
    assert!(!markview_port_open(port));
}

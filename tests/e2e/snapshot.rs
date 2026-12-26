use crate::common::*;

#[test]
fn a_snapshot_matches_the_single_endpoints_and_answers_304_until_something_changes() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let cookie = login(&h);
    let workstream = workstream(&h, &cookie);
    let host = format!("127.0.0.1:{}", h.port);
    let read = |query: &str, etag: Option<&str>| {
        let path = format!("/api/snapshot{query}");
        let held: Vec<_> = etag.into_iter().map(|e| ("If-None-Match", e)).collect();
        req_with(h.port, "GET", &path, &host, Some(&cookie), None, &held)
    };
    let etag_of = |head: &str| {
        head.lines()
            .find_map(|line| line.strip_prefix("etag: "))
            .unwrap()
            .trim()
            .to_string()
    };

    let (status, head, body) = read("?linked=run_missing", None);
    assert_eq!(status, 200);
    let snapshot = json(&body);
    for (part, path) in [
        ("overview", "/api/overview"),
        ("questions", "/api/questions"),
        ("artifacts", "/api/artifacts"),
        ("planning", "/api/planning"),
        ("settings", "/api/settings"),
    ] {
        assert_eq!(snapshot[part], get(&h, &cookie, path), "{part}");
    }
    assert_eq!(snapshot["runs"]["listed"]["total"], 0);
    assert!(snapshot["runs"]["matching"].is_null());
    assert_eq!(snapshot["runs"]["linked"]["total"], 0);

    let etag = etag_of(&head);
    let (status, _, body) = read("?linked=run_missing", Some(&etag));
    assert_eq!((status, body.as_str()), (304, ""));

    let path = format!("/api/workstreams/{workstream}/priority");
    assert_eq!(post(&h, &cookie, &path, r#"{"priority":"later"}"#).0, 200);
    let (status, head, _) = read("?linked=run_missing", Some(&etag));
    assert_eq!(status, 200);
    assert_ne!(etag_of(&head), etag);
}

#[test]
fn a_snapshot_needs_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let h = start(dir.path(), "demo");
    let host = format!("127.0.0.1:{}", h.port);
    assert_eq!(
        req(h.port, "GET", "/api/snapshot", &host, None, None).0,
        401
    );
}

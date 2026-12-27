//! One conditional read of everything the page polls, so an unchanged state costs
//! a `304`. Each part is the hub's own reply to the matching single endpoint, so a
//! part can fail by itself.

use super::{error_body, unreachable_hub, Shared};
use crate::daemon::{call, Request};
use crate::run_list::{RunFilter, SortColumn, DEFAULT_PAGE, LARGEST_PAGE};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

/// Times that move on every observation. They stay out of the `ETag`; a `304`
/// carries their current values so the ages shown from them do not freeze.
const VOLATILE: [&str; 6] = [
    "last_checked_ms",
    "read_ms",
    "last_seen_ms",
    "last_sync_ms",
    "last_success_ms",
    "observation_ms",
];
/// Current values of the body's `volatile` pointers, in the same order.
const VOLATILE_HEADER: HeaderName = HeaderName::from_static("x-drover-volatile");

#[derive(Deserialize)]
pub(super) struct SnapshotQuery {
    workstream_id: Option<String>,
    host: Option<String>,
    map_id: Option<String>,
    search: Option<String>,
    run_limit: Option<usize>,
    search_limit: Option<usize>,
    /// Also read the All agent runs page in this order, over all retained runs.
    sort: Option<SortColumn>,
    #[serde(default)]
    descending: bool,
    /// Leave archived runs out of the sorted page.
    #[serde(default)]
    unarchived: bool,
    /// Comma-separated IDs of runs the page links to or shows, listed or not.
    linked: Option<String>,
}

pub(super) async fn snapshot(
    State(app): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    let socket = &app.socket;
    let scope = RunFilter {
        workstream_id: query.workstream_id,
        host: query.host,
        map_id: query.map_id,
        ..Default::default()
    };
    let search = query.search.filter(|search| !search.is_empty());
    let sorted_filter = query.sort.map(|sort| RunFilter {
        search: search.clone(),
        unarchived: query.unarchived,
        sort: Some(sort),
        descending: query.descending,
        ..Default::default()
    });
    let run_want = query.run_limit.unwrap_or(DEFAULT_PAGE);
    let search_want = query.search_limit.unwrap_or(DEFAULT_PAGE);
    // The sorted page replaces whichever of the two the page would show.
    let sorted_want = if search.is_some() {
        search_want
    } else {
        run_want
    };
    let (overview, questions, panes, hosts, artifacts, planning, settings, pages) = tokio::join!(
        call(socket, &Request::Overview),
        part(socket, Request::Questions),
        part(socket, Request::Panes),
        part(socket, Request::Hosts),
        part(socket, Request::Artifacts),
        part(socket, Request::Planning),
        part(socket, Request::Settings),
        async {
            tokio::join!(
                run_pages(socket, scope, run_want),
                async {
                    let filter = RunFilter {
                        search: Some(search?),
                        ..Default::default()
                    };
                    Some(run_pages(socket, filter, search_want).await)
                },
                async { Some(run_pages(socket, sorted_filter?, sorted_want).await) },
                // Attention spans retained history, independently of the browsing window.
                run_pages(
                    socket,
                    RunFilter {
                        attention: true,
                        ..Default::default()
                    },
                    usize::MAX,
                ),
            )
        },
    );
    // An unreachable hub fails the whole read, as it does for a single endpoint.
    let overview = match overview {
        Ok(overview) => overview,
        Err(error) => return unreachable_hub(error),
    };
    let (listed, matching, sorted, attention) = pages;

    let held: HashSet<&str> = [
        Some(&listed),
        matching.as_ref(),
        sorted.as_ref(),
        Some(&attention),
    ]
    .into_iter()
    .flatten()
    .filter_map(|page| page["runs"].as_array())
    .flatten()
    .filter_map(|run| run["id"].as_str())
    .collect();
    let unlisted: Vec<String> = query
        .linked
        .iter()
        .flat_map(|ids| ids.split(','))
        .filter(|id| !id.is_empty() && !held.contains(id))
        .map(str::to_owned)
        .collect();
    let linked = if unlisted.is_empty() {
        None
    } else {
        let filter = RunFilter {
            ids: unlisted,
            ..Default::default()
        };
        Some(run_pages(socket, filter, usize::MAX).await)
    };
    let body = json!({
        "ok": true,
        "overview": overview,
        "questions": questions,
        "panes": panes,
        "hosts": hosts,
        "artifacts": artifacts,
        "planning": planning,
        "settings": settings,
        "runs": {"listed": listed, "matching": matching, "sorted": sorted, "attention": attention, "linked": linked},
    });
    respond_if_changed(body, &headers)
}

async fn part(socket: &Path, request: Request) -> Value {
    call(socket, &request)
        .await
        .unwrap_or_else(|error| error_body(&error))
}

/// Read up to `want` runs in as few hub pages as its page limit allows.
async fn run_pages(socket: &Path, filter: RunFilter, want: usize) -> Value {
    let mut runs = Vec::new();
    let mut cursor = None;
    // A sorted order moves as agents report, which voids a cursor mid-walk.
    let mut restarts = 3;
    loop {
        let continuing = cursor.is_some();
        let request = Request::RunSummariesV1 {
            filter: filter.clone(),
            cursor,
            limit: Some(want.saturating_sub(runs.len()).min(LARGEST_PAGE)),
        };
        let mut page = part(socket, request).await;
        let Some(page_runs) = page["runs"].as_array_mut() else {
            if continuing && restarts > 0 {
                restarts -= 1;
                runs.clear();
                cursor = None;
                continue;
            }
            return page;
        };
        runs.append(page_runs);
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() || runs.len() >= want {
            page["runs"] = Value::Array(runs);
            return page;
        }
    }
}

/// Answer `304` when the request already holds this state.
fn respond_if_changed(mut body: Value, request: &HeaderMap) -> Response {
    let mut volatile = Vec::new();
    let mut stable = body.clone();
    take_volatile(&mut stable, &mut String::new(), &mut volatile);
    let (pointers, values): (Vec<_>, Vec<_>) = volatile.into_iter().unzip();
    stable["volatile"] = json!(pointers);
    body["volatile"] = stable["volatile"].clone();

    let etag = format!("\"{}\"", crate::sha256_hex(stable.to_string().as_bytes()));
    // A proxy that compresses the reply marks the tag weak, which still matches.
    let held = request
        .get(header::IF_NONE_MATCH)
        .and_then(|held| held.to_str().ok())
        .is_some_and(|held| {
            held.split(',')
                .any(|tag| tag.trim().trim_start_matches("W/") == etag)
        });
    let header_value = |text: &str| {
        HeaderValue::from_str(text).expect("hex digits and JSON numbers are visible ASCII")
    };
    let mut response = if held {
        let current = header_value(&Value::Array(values).to_string());
        (StatusCode::NOT_MODIFIED, [(VOLATILE_HEADER, current)]).into_response()
    } else {
        Json(body).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::ETAG, header_value(&etag));
    response
}

/// Null every volatile field, recording its JSON pointer and former value.
fn take_volatile(value: &mut Value, pointer: &mut String, taken: &mut Vec<(String, Value)>) {
    let mut visit = |key: &str, child: &mut Value| {
        let parent = pointer.len();
        pointer.push('/');
        pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
        if VOLATILE.contains(&key) {
            taken.push((pointer.clone(), child.take()));
        } else {
            take_volatile(child, pointer, taken);
        }
        pointer.truncate(parent);
    };
    match value {
        Value::Object(map) => map.iter_mut().for_each(|(key, child)| visit(key, child)),
        Value::Array(items) => items
            .iter_mut()
            .enumerate()
            .for_each(|(index, child)| visit(&index.to_string(), child)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(body: Value, if_none_match: Option<&HeaderValue>) -> Response {
        let mut request = HeaderMap::new();
        if let Some(etag) = if_none_match {
            request.insert(header::IF_NONE_MATCH, etag.clone());
        }
        respond_if_changed(body, &request)
    }

    fn host(seen: u64, state: &str) -> Value {
        json!({"hosts": [{"last_seen_ms": seen, "state": state}]})
    }

    #[test]
    fn a_moved_observation_time_is_unchanged_and_carries_its_new_value() {
        let first = answer(host(1, "connected"), None);
        let etag = first.headers()[header::ETAG].clone();

        let second = answer(host(2, "connected"), Some(&etag));

        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(second.headers()[VOLATILE_HEADER], "[2]");
        assert_eq!(second.headers()[header::ETAG], etag);
    }

    #[test]
    fn a_tag_a_proxy_marked_weak_still_matches() {
        let etag = answer(host(1, "connected"), None).headers()[header::ETAG].clone();
        let weak = format!("\"other\", W/{}", etag.to_str().unwrap());

        let second = answer(host(1, "connected"), Some(&weak.parse().unwrap()));

        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    }

    #[test]
    fn a_changed_state_is_sent_in_full() {
        let first = answer(host(1, "connected"), None);
        let etag = first.headers()[header::ETAG].clone();

        let second = answer(host(1, "unreachable"), Some(&etag));

        assert_eq!(second.status(), StatusCode::OK);
        assert_ne!(second.headers()[header::ETAG], etag);
    }

    #[test]
    fn pointers_name_each_volatile_field() {
        let mut body = json!({"a/b": [{"read_ms": 5, "kept": 1}]});
        let mut taken = Vec::new();

        take_volatile(&mut body, &mut String::new(), &mut taken);

        assert_eq!(taken, [("/a~1b/0/read_ms".to_string(), json!(5))]);
        assert_eq!(body, json!({"a/b": [{"read_ms": null, "kept": 1}]}));
    }
}

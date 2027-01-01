use super::socket::serve_conn;
use super::{BoundSocket, Hub, McpSetup, Request, Response, SourceSweep, HOST_POLL};
use crate::herdr::HerdrClient;
use crate::host::{Link, RemoteConfig};
use crate::state::Store;
use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// Keep every link checked, and reconcile uncertain launches once it is back.
pub(super) async fn monitor(hub: Arc<Hub>) {
    let mut tasks = tokio::task::JoinSet::new();
    let local = hub.clone();
    tasks.spawn(async move {
        loop {
            let response = local.handle(Request::Panes).await;
            if let Response::Err { error, .. } = response {
                eprintln!("local host observation failed: {error}");
            }
            local.finish_exits().await;
            local.rename_stale_tabs();
            tokio::time::sleep(HOST_POLL).await;
        }
    });
    let mut monitored: BTreeMap<String, Arc<Link>> = BTreeMap::new();
    loop {
        let snapshot = hub.remotes.lock().unwrap().clone();
        for (id, link) in snapshot {
            if monitored
                .get(&id)
                .is_some_and(|old| Arc::ptr_eq(old, &link))
            {
                continue;
            }
            monitored.insert(id.clone(), link.clone());
            let (id, link, hub) = (id.clone(), link.clone(), hub.clone());
            tasks.spawn(async move {
                loop {
                    if !hub
                        .remotes
                        .lock()
                        .unwrap()
                        .get(&id)
                        .is_some_and(|current| Arc::ptr_eq(current, &link))
                    {
                        break;
                    }
                    let was_connected = link.is_connected();
                    if link.ping().await {
                        if !was_connected {
                            let ids: HashSet<_> = hub
                                .store
                                .lock()
                                .unwrap()
                                .data
                                .runs
                                .iter()
                                .filter(|r| r.host == id)
                                .map(|r| r.id.clone())
                                .collect();
                            hub.reconcile_retries
                                .lock()
                                .unwrap()
                                .retain(|run, _| !ids.contains(run));
                        }
                        hub.sync_remote_host(&id, &link).await;
                        hub.reconcile_host(&id, &link).await;
                        let panes = hub.host_panes(&id).await;
                        hub.record_attention_observation(&id, &panes);
                    }
                    tokio::time::sleep(HOST_POLL).await;
                }
            });
        }
        monitored.retain(|id, _| hub.remotes.lock().unwrap().contains_key(id));
        tokio::time::sleep(HOST_POLL).await;
        while let Some(result) = tasks.try_join_next() {
            if let Err(error) = result {
                std::panic::resume_unwind(error.into_panic());
            }
        }
    }
}

/// Each callback belongs to one configured route. Removed/replaced links can
/// finish an observation, but cannot enroll or overwrite the current route.
pub(super) fn configured_link(
    store: &Arc<Mutex<Store>>,
    cfg: RemoteConfig,
    target: Option<crate::herdr::HerdrTarget>,
) -> Arc<Link> {
    let epoch = crate::random_hex(12);
    let (pinned, saved) = {
        let mut store = store.lock().unwrap();
        let host = if let Some(index) = store.data.hosts.iter().position(|h| h.id == cfg.id) {
            &mut store.data.hosts[index]
        } else {
            store.data.hosts.push(crate::state::HostRecord {
                id: cfg.id.clone(),
                target: cfg.target.clone(),
                spoke_id: None,
                link_status: None,
                herdr_target: None,
            });
            store.data.hosts.last_mut().unwrap()
        };
        host.target = cfg.target.clone();
        if let Some(target) = target {
            host.herdr_target = Some(target);
        }
        let values = (host.spoke_id.clone(), host.link_status.clone());
        store
            .data
            .remote_config_epochs
            .insert(cfg.id.clone(), epoch.clone());
        values
    };
    let (st, id, key) = (store.clone(), cfg.id.clone(), epoch.clone());
    let save_pin: crate::host::PinSaver = Box::new(move |pin| {
        let mut store = st.lock().unwrap();
        anyhow::ensure!(
            store.data.remote_config_epochs.get(&id) == Some(&key),
            "host route was replaced; obsolete enrollment refused"
        );
        store.set_host_pin(&id, pin)
    });
    let (st, id, key) = (store.clone(), cfg.id.clone(), epoch);
    let save_status: crate::host::StatusSaver = Box::new(move |status| {
        let mut store = st.lock().unwrap();
        anyhow::ensure!(
            store.data.remote_config_epochs.get(&id) == Some(&key),
            "host route was replaced; obsolete observation refused"
        );
        store.set_host_status(&id, status)
    });
    Link::new(cfg, pinned, saved, save_pin, save_status)
}

pub async fn run_configured(
    listener: BoundSocket,
    store: Store,
    herdr: HerdrClient,
    mcp: McpSetup,
    remotes: Vec<RemoteConfig>,
    settings: crate::settings::Settings,
) -> Result<()> {
    // The state tier is the parent of the MCP directory. Logging is best effort.
    if let Some(dir) = mcp.dir.parent() {
        crate::log::init(dir);
        crate::log::Event::new(crate::log::Level::Info, "hub_start").emit();
    }
    let mut store = store;
    let config = settings.effective();
    store.data.launch_defaults = config.defaults.clone();
    store.data.hub_cli = Some(crate::build_commander::HubCli {
        exe: mcp.exe.clone(),
        socket: mcp.socket.clone(),
    });
    // Config is authoritative once the owner has selected Local, including an
    // explicit Automatic choice. Untouched legacy Core identity is preserved.
    // Neither path rewrites a historical run's recorded target.
    if config.local_target_selected || config.local_target.is_some() {
        store.data.local_herdr_target = Some(
            config
                .local_target
                .clone()
                .unwrap_or_else(|| herdr.target()),
        );
    } else if store
        .data
        .local_herdr_target
        .as_ref()
        .is_none_or(|t| t.backend == crate::herdr::HerdrBackend::Tui)
    {
        store.data.local_herdr_target = Some(herdr.target());
    }
    store.save()?;
    let store = Arc::new(Mutex::new(store));
    let mut links = BTreeMap::new();
    for cfg in remotes {
        let target = config
            .hosts
            .get(&cfg.id)
            .and_then(|host| host.herdr_target.clone());
        links.insert(cfg.id.clone(), configured_link(&store, cfg, target));
    }
    let hub = Arc::new(Hub {
        authentication: Default::default(),
        authentication_admissions: Default::default(),
        authentication_confirmations: Default::default(),
        store,
        herdr,
        remotes: Mutex::new(links),
        settings: Mutex::new(settings),
        mcp,
        answered: tokio::sync::Notify::new(),
        client_versions: Mutex::default(),
        auto_close_graces: Mutex::default(),
        interactions: tokio::sync::Mutex::new(()),
        workspace_lock: tokio::sync::Mutex::new(()),
        host_observations: Mutex::new(Weak::new()),
        host_reading: Default::default(),
        host_snapshot: Mutex::new(None),
        github_observations: tokio::sync::Mutex::new(()),
        github_session: Default::default(),
        github_checked: Default::default(),
        github_pressed: Default::default(),
        reconcile_retries: Default::default(),
        absences: Default::default(),
        returns: Default::default(),
        source_launches: Default::default(),
        tab_renames: Default::default(),
        tab_rename_retries: Default::default(),
        source_observations: Mutex::new(HashMap::new()),
        local_map_reads: Arc::default(),
        active_waits: Mutex::new(HashMap::new()),
        resuming_prompts: Mutex::new(HashSet::new()),
        screen_holds: Default::default(),
        wake_claim_failures_logged: Mutex::default(),
        history_reader: Arc::new(tokio::sync::Mutex::new(crate::history::Reader::default())),
    });
    // Store::open preserves Running and turns interrupted input intents into
    // DeliveryUnknown. Only an explicit None can resume after this crash gap.
    let recorded: Vec<_> = hub
        .store
        .lock()
        .unwrap()
        .data
        .runs
        .iter()
        .map(|r| r.id.clone())
        .collect();
    for id in recorded {
        hub.resume_first_prompt(&id);
    }
    for sweep in [SourceSweep::RefreshMaps, SourceSweep::ReleaseClaims] {
        tokio::spawn(hub.clone().run_source_sweep(sweep, Duration::from_secs(5)));
    }
    let observing = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let Err(error) = observing.refresh_github().await {
                eprintln!(
                    "GitHub refresh unavailable; last-known observations retained: {error:#}"
                );
            }
        }
    });
    let waking = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            waking.wake_saved_answers().await;
            waking.deliver_owner_prompts().await;
        }
    });
    let closing = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            closing.auto_close_tick().await;
        }
    });
    let markview = hub.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            markview.markview_sweep().await;
        }
    });
    tokio::spawn(monitor(hub.clone()));
    loop {
        let (stream, _) = crate::accept_unix(&listener).await;
        let hub = hub.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_conn(hub, stream).await {
                eprintln!("daemon connection error: {e:#}");
            }
        });
    }
}

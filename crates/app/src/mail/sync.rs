//! Process-wide account downloads continue while Arke is open, including with Email closed.
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_mail::{Account, SyncProgress};
use gpui::{App, BorrowAppContext as _, Global};

use super::service;
use crate::settings::SettingsStore;

const INTERVAL: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Default)]
pub(super) struct Status {
    pub(super) running: bool,
    pub(super) progress: Option<SyncProgress>,
    pub(super) error: bool,
    pub(super) completed_revision: u64,
}

struct Job {
    account: Account,
    cancel: Arc<AtomicBool>,
    generation: u64,
    finished: Option<Instant>,
    paused: bool,
    again: bool,
    status: Status,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

enum Event {
    Progress(String, u64, SyncProgress),
    Finished(String, u64, bool),
}

pub(super) struct Synchronizer {
    jobs: HashMap<String, Job>,
    sender: flume::Sender<Event>,
    sequence: u64,
}

impl Global for Synchronizer {}

pub(crate) fn init(cx: &mut App) {
    if cx.has_global::<Synchronizer>() {
        return;
    }
    let (tx, rx) = flume::bounded(64);
    cx.set_global(Synchronizer {
        jobs: HashMap::new(),
        sender: tx,
        sequence: 0,
    });
    let settings = SettingsStore::global(cx);
    cx.observe(&settings, |_, cx| reconcile(cx)).detach();
    cx.on_app_quit(|cx| {
        if let Some(state) = cx.try_global::<Synchronizer>() {
            for job in state.jobs.values() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
        async {}
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv_async().await {
            cx.update(|cx| {
                cx.update_global::<Synchronizer, _>(|state, _| match event {
                    Event::Progress(key, generation, progress) => {
                        if let Some(job) = state.jobs.get_mut(&key)
                            && job.generation == generation
                        {
                            if progress.complete {
                                job.status.completed_revision += 1;
                            }
                            job.status.progress = Some(progress);
                        }
                    }
                    Event::Finished(key, generation, failed) => {
                        if let Some(job) = state.jobs.get_mut(&key)
                            && job.generation == generation
                        {
                            job.status.running = false;
                            job.status.error = failed && !job.again && !job.paused;
                            job.status.completed_revision += 1;
                            job.finished = if job.again {
                                None
                            } else {
                                Some(Instant::now())
                            };
                            job.again = false;
                        }
                    }
                });
                reconcile(cx);
            });
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        // Allow the first window and its settings to appear before beginning network work.
        cx.background_executor().timer(Duration::from_secs(3)).await;
        loop {
            cx.update(reconcile);
            cx.background_executor()
                .timer(Duration::from_secs(10))
                .await;
        }
    })
    .detach();
}

fn reconcile(cx: &mut App) {
    if !cx.has_global::<Synchronizer>() {
        return;
    }
    let accounts = service::accounts(cx);
    let wanted: HashMap<_, _> = accounts
        .into_iter()
        .map(|account| (service::key(&account), account))
        .collect();
    let launches = cx.update_global::<Synchronizer, _>(|state, _| {
        state.jobs.retain(|key, _| wanted.contains_key(key));
        for (key, account) in wanted {
            state.jobs.entry(key).or_insert_with(|| Job {
                account,
                cancel: Arc::new(AtomicBool::new(false)),
                generation: 0,
                finished: None,
                paused: false,
                again: false,
                status: Status::default(),
            });
        }
        // One active account at a time bounds bandwidth, memory and database pressure.
        if state.jobs.values().any(|job| job.status.running) {
            return Vec::new();
        }
        let chosen = state
            .jobs
            .iter()
            .filter(|(_, job)| {
                !job.paused && job.finished.is_none_or(|at| at.elapsed() >= INTERVAL)
            })
            .min_by_key(|(_, job)| job.finished)
            .map(|(key, _)| key.clone());
        let Some(key) = chosen else { return Vec::new() };
        state.sequence += 1;
        let job = state.jobs.get_mut(&key).expect("selected account exists");
        job.cancel = Arc::new(AtomicBool::new(false));
        job.generation = state.sequence;
        job.status.running = true;
        job.status.error = false;
        vec![(
            key,
            job.generation,
            job.account.clone(),
            Arc::clone(&job.cancel),
            state.sender.clone(),
        )]
    });
    for (key, generation, account, cancel, sender) in launches {
        arke_platform::spawn_thread("mail-sync", move || {
            let result = service::synchronize(&account, &cancel, |progress| {
                let _ = sender.try_send(Event::Progress(key.clone(), generation, progress));
            });
            let _ = sender.send(Event::Finished(key, generation, result.is_err()));
        });
    }
}

pub(super) fn status(account: &Account, cx: &App) -> Option<Status> {
    cx.try_global::<Synchronizer>()?
        .jobs
        .get(&service::key(account))
        .map(|job| job.status.clone())
}

pub(super) fn sync_now(account: &Account, cx: &mut App) {
    if !cx.has_global::<Synchronizer>() {
        return;
    }
    cx.update_global::<Synchronizer, _>(|state, _| {
        if let Some(job) = state.jobs.get_mut(&service::key(account)) {
            if job.status.running {
                job.again = true;
                job.cancel.store(true, Ordering::Relaxed);
            } else {
                job.finished = None;
            }
            job.paused = false;
        }
    });
    reconcile(cx);
}

pub(super) fn pause(account: &Account, cx: &mut App) {
    if !cx.has_global::<Synchronizer>() {
        return;
    }
    cx.update_global::<Synchronizer, _>(|state, _| {
        if let Some(job) = state.jobs.get_mut(&service::key(account)) {
            job.paused = true;
            job.cancel.store(true, Ordering::Relaxed);
        }
    });
}

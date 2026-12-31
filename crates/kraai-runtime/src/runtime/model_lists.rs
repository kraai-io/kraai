use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use color_eyre::eyre::{Result, eyre};
use kraai_persistence::{
    LEASE_DURATION, LEASE_RENEWAL_INTERVAL, ModelListVersion, SqliteModelListStore,
};
use kraai_provider_core::{
    Provider, ProviderError, ProviderManager, ProviderModelCacheRefreshError,
};
use kraai_types::ProviderId;
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, Interval};
use tokio_util::sync::CancellationToken;

use super::core::RuntimeCore;
use crate::{Event, RuntimeError, RuntimeResult};

pub(crate) const MAX_AGE: Duration = Duration::from_secs(10 * 60);
pub(crate) const MANUAL_MAX_AGE: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const WALL_CLOCK_CHECK_INTERVAL: Duration = Duration::from_secs(60);
const FAILURE_BACKOFF: Duration = Duration::from_secs(2 * 60);
const SYNC_CONCURRENCY: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refetch {
    Never,
    Missing,
    OlderThan(Duration),
    Always,
}

impl Refetch {
    fn due(self, now: i64, current: Option<&ModelListVersion>, backoff_until: Option<i64>) -> bool {
        match self {
            Self::Never => false,
            Self::Missing => current.is_none(),
            Self::Always => true,
            Self::OlderThan(max_age) => {
                refresh_delay(now, max_age, current, backoff_until).is_zero()
            }
        }
    }
}

fn refresh_delay(
    now: i64,
    max_age: Duration,
    current: Option<&ModelListVersion>,
    backoff_until: Option<i64>,
) -> Duration {
    let expires = current.map(|version| version.fetched_at.saturating_add(millis(max_age)));
    let deadline = expires.max(backoff_until).unwrap_or(now);
    Duration::from_millis(deadline.max(now).abs_diff(now))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyncRequest {
    max_age: Duration,
    report_failures: bool,
}

impl SyncRequest {
    pub(crate) const POLL: Self = Self {
        max_age: MAX_AGE,
        report_failures: false,
    };
    pub(crate) const REFRESH: Self = Self {
        max_age: MANUAL_MAX_AGE,
        report_failures: false,
    };
    pub(crate) const CONFIG_LOADED: Self = Self {
        max_age: MAX_AGE,
        report_failures: true,
    };

    fn merge(self, other: Self) -> Self {
        Self {
            max_age: self.max_age.min(other.max_age),
            report_failures: self.report_failures || other.report_failures,
        }
    }
}

pub(crate) struct ModelListSync {
    store: SqliteModelListStore,
    state: Mutex<SyncState>,
    requested: Notify,
    refetches: Mutex<JoinSet<()>>,
}

#[derive(Default)]
struct SyncState {
    installed: BTreeMap<ProviderId, ModelListVersion>,
    backoff: BTreeMap<ProviderId, Backoff>,
    recheck_versions: bool,
    loads: BTreeMap<ProviderId, broadcast::Sender<RuntimeResult<()>>>,
    refetching: BTreeSet<ProviderId>,
    installers: BTreeMap<ProviderId, Arc<AsyncMutex<()>>>,
    generation: CancellationToken,
    requested: Option<SyncRequest>,
}

#[derive(Clone)]
struct Backoff {
    source: String,
    until: i64,
}

impl SyncState {
    fn poll_delays(&self, providers: &ProviderManager, now: i64) -> impl Iterator<Item = Duration> {
        let retry = self.recheck_versions || !self.loads.is_empty();
        let refreshes = providers.providers().filter_map(move |(id, provider)| {
            let source = provider.model_list_source()?;
            let current = self.installed.get(id).filter(|v| v.source == source);
            let backoff = self.backoff.get(id).filter(|b| b.source == source);
            Some(refresh_delay(
                now,
                MAX_AGE,
                current,
                backoff.map(|b| b.until),
            ))
        });
        retry.then_some(Duration::ZERO).into_iter().chain(refreshes)
    }

    fn finish_load(&mut self, provider: &ProviderId, result: RuntimeResult<()>) {
        if let Some(load) = self.loads.remove(provider) {
            let _ = load.send(result);
        }
    }
}

#[derive(Default)]
pub(crate) struct SyncOutcome {
    pub(crate) changed: bool,
    pub(crate) failures: Vec<ProviderModelCacheRefreshError>,
}

#[derive(Default)]
struct ProviderSync {
    installed: Option<ModelListVersion>,
    backoff: Option<Backoff>,
    retry_stored: bool,
    failure: Option<String>,
}

impl ModelListSync {
    pub(crate) fn new(store: SqliteModelListStore) -> Self {
        Self {
            store,
            state: Mutex::default(),
            requested: Notify::new(),
            refetches: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, SyncState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn refetches(&self) -> MutexGuard<'_, JoinSet<()>> {
        self.refetches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn reset(&self) {
        let mut state = self.state();
        state.loads.clear();
        state.installed.clear();
        state.backoff.clear();
        state.refetching.clear();
        state.installers.clear();
        std::mem::take(&mut state.generation).cancel();
        drop(state);
        self.requested.notify_one();
    }

    pub(crate) fn request_sync(&self, request: SyncRequest) {
        let mut state = self.state();
        state.requested = Some(
            state
                .requested
                .map_or(request, |requested| requested.merge(request)),
        );
        drop(state);
        self.requested.notify_one();
    }

    fn take_request(&self) -> Option<SyncRequest> {
        self.state().requested.take()
    }

    async fn sync(
        &self,
        providers: &ProviderManager,
        only: Option<&ProviderId>,
        generation: &CancellationToken,
        now: i64,
        refetch: Refetch,
    ) -> Result<SyncOutcome> {
        {
            let mut state = self.state();
            if generation.is_cancelled() {
                return Ok(SyncOutcome::default());
            }
            if only.is_none() {
                state.recheck_versions = false;
            }
        }
        let stored = self.store.versions().await.inspect_err(|_| {
            self.state().recheck_versions = true;
        })?;
        let mut pending = providers.providers().filter_map(|(id, provider)| {
            if only.is_some_and(|only| only != id) {
                return None;
            }
            let source = provider.model_list_source()?;
            let mut state = self.state();
            if generation.is_cancelled() {
                return None;
            }
            Some(ProviderSyncTask {
                generation: generation.clone(),
                installer: state.installers.entry(id.clone()).or_default().clone(),
                store: self.store.clone(),
                id: id.clone(),
                provider: provider.clone(),
                stored: stored.get(id).cloned(),
                installed: state
                    .installed
                    .get(id)
                    .filter(|v| v.source == source)
                    .cloned(),
                backoff_until: state
                    .backoff
                    .get(id)
                    .filter(|b| b.source == source)
                    .map(|b| b.until),
                source,
                now,
                refetch,
            })
        });
        let mut tasks = JoinSet::new();
        let mut outcome = SyncOutcome::default();
        loop {
            while tasks.len() < SYNC_CONCURRENCY && !generation.is_cancelled() {
                let Some(task) = pending.next() else {
                    break;
                };
                tasks.spawn(task.run());
            }
            let Some(joined) = tasks.join_next().await else {
                break;
            };
            let mut state = self.state();
            if generation.is_cancelled() {
                state.recheck_versions = true;
                drop(state);
                self.request_sync(SyncRequest::POLL);
                continue;
            }
            let (provider_id, result) = match joined {
                Ok(joined) => joined,
                Err(error) => {
                    state.recheck_versions = true;
                    let message = format!("Model list sync task failed: {error}");
                    if let Some(id) = only {
                        state.finish_load(id, Err(RuntimeError::unavailable(&message)));
                    }
                    drop(state);
                    outcome.failures.push(ProviderModelCacheRefreshError {
                        provider_id: only
                            .cloned()
                            .unwrap_or_else(|| ProviderId::new("<unknown>")),
                        message,
                    });
                    continue;
                }
            };
            if let Some(version) = result.installed {
                outcome.changed = true;
                if state.installed.get(&provider_id).is_some_and(|current| {
                    current.source == version.source && current.fetched_at > version.fetched_at
                }) {
                    state.recheck_versions = true;
                    continue;
                }
                state.installed.insert(provider_id.clone(), version);
                state.backoff.remove(&provider_id);
                state.finish_load(&provider_id, Ok(()));
            } else if result.retry_stored {
                state.recheck_versions = true;
            }
            if let Some(backoff) = result.backoff {
                state.backoff.insert(provider_id.clone(), backoff);
            }
            if let Some(message) = result.failure {
                state.finish_load(&provider_id, Err(RuntimeError::unavailable(&message)));
                drop(state);
                outcome.failures.push(ProviderModelCacheRefreshError {
                    provider_id,
                    message,
                });
            }
        }
        Ok(outcome)
    }
}

struct ProviderSyncTask {
    generation: CancellationToken,
    installer: Arc<AsyncMutex<()>>,
    store: SqliteModelListStore,
    id: ProviderId,
    provider: Arc<dyn Provider>,
    source: String,
    stored: Option<ModelListVersion>,
    installed: Option<ModelListVersion>,
    backoff_until: Option<i64>,
    now: i64,
    refetch: Refetch,
}

impl ProviderSyncTask {
    async fn run(self) -> (ProviderId, ProviderSync) {
        let mut result = ProviderSync::default();
        let mut current = self.installed.clone();
        let mut seen = self.stored.clone();
        if let Some(stored) = &self.stored
            && stored.source == self.source
            && current
                .as_ref()
                .is_none_or(|current| stored.fetched_at > current.fetched_at)
        {
            let installed = tokio::select! {
                biased;
                () = self.generation.cancelled() => return (self.id, result),
                installed = self.install_stored() => installed,
            };
            match installed {
                Ok(version) => {
                    seen = Some(version.clone());
                    current = Some(version.clone());
                    result.installed = Some(version);
                }
                Err(error) => {
                    result.retry_stored = true;
                    tracing::warn!(id = %self.id, error = %format!("{error:#}"), "Ignoring unusable stored model list");
                }
            }
        }

        if self.generation.is_cancelled()
            || !self
                .refetch
                .due(self.now, current.as_ref(), self.backoff_until)
        {
            return (self.id, result);
        }
        let now = unix_millis().max(self.now);
        let claimed_until = now.saturating_add(millis(LEASE_DURATION));
        let claimed = if self.refetch == Refetch::Always {
            self.store
                .claim_any_version(&self.id, now, claimed_until)
                .await
        } else {
            self.store
                .claim(&self.id, seen.as_ref(), now, claimed_until)
                .await
        };
        match claimed {
            Ok(true) => {}
            Ok(false) => return (self.id, result),
            Err(error) => {
                result.failure = Some(format!("{error:#}"));
                return (self.id, result);
            }
        }
        let Some((fetched, mut claimed_until)) = self.fetch_holding_claim(claimed_until).await
        else {
            if !self.generation.is_cancelled() {
                tracing::warn!(id = %self.id, "Lost the model list claim to another fetch");
            }
            return (self.id, result);
        };
        let saved = self
            .install_fetched(fetched, &mut claimed_until, &mut result)
            .await;
        self.release(claimed_until).await;
        if let Err(error) = saved {
            let failed_at = unix_millis().max(self.now);
            result.backoff = Some(Backoff {
                source: self.source,
                until: failed_at.saturating_add(millis(FAILURE_BACKOFF)),
            });
            result.failure = Some(format!("{error:#}"));
        }
        (self.id, result)
    }

    async fn install_fetched(
        &self,
        fetched: Result<serde_json::Value>,
        claimed_until: &mut i64,
        result: &mut ProviderSync,
    ) -> Result<()> {
        let list = fetched?;
        let _install = self.installer.lock().await;
        let now = unix_millis().max(self.now);
        let until = now.saturating_add(millis(LEASE_DURATION));
        if !self.store.renew(&self.id, *claimed_until, until).await? {
            tracing::warn!(id = %self.id, "Lost the model list claim before installing");
            return Ok(());
        }
        *claimed_until = until;
        tokio::select! {
            biased;
            () = self.generation.cancelled() => return Ok(()),
            installed = self.provider.install_model_list(list.clone()) => installed?,
        }
        let version = ModelListVersion {
            source: self.source.clone(),
            fetched_at: now,
        };
        match self.store.save(&self.id, until, &version, &list).await {
            Ok(Some(saved)) => result.installed = Some(saved),
            Ok(None) => {
                tracing::warn!(id = %self.id, "Lost the model list claim before saving");
            }
            Err(error) => {
                result.installed = Some(version);
                return Err(error);
            }
        }
        Ok(())
    }

    async fn release(&self, claimed_until: i64) {
        if let Err(error) = self.store.release(&self.id, claimed_until).await {
            tracing::warn!(id = %self.id, error = %format!("{error:#}"), "Unable to release model list claim");
        }
    }

    async fn fetch_holding_claim(
        &self,
        mut claimed_until: i64,
    ) -> Option<(Result<serde_json::Value>, i64)> {
        let fetch = self.provider.fetch_model_list();
        tokio::pin!(fetch);
        let mut renewal = tokio::time::interval_at(
            tokio::time::Instant::now() + LEASE_RENEWAL_INTERVAL,
            LEASE_RENEWAL_INTERVAL,
        );
        renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = self.generation.cancelled() => {
                    self.release(claimed_until).await;
                    return None;
                }
                fetched = &mut fetch => return Some((fetched, claimed_until)),
                _ = renewal.tick() => {
                    let until = unix_millis()
                        .max(self.now)
                        .saturating_add(millis(LEASE_DURATION));
                    match self.store.renew(&self.id, claimed_until, until).await {
                        Ok(true) => claimed_until = until,
                        Ok(false) => return None,
                        Err(error) => {
                            tracing::warn!(id = %self.id, error = %format!("{error:#}"), "Unable to renew model list claim");
                        }
                    }
                }
            }
        }
    }

    async fn install_stored(&self) -> Result<ModelListVersion> {
        let _install = self.installer.lock().await;
        let stored = self
            .store
            .read(&self.id)
            .await?
            .filter(|stored| stored.version.source == self.source)
            .ok_or_else(|| eyre!("Stored model list changed source"))?;
        self.provider.install_model_list(stored.data).await?;
        Ok(stored.version)
    }
}

impl RuntimeCore {
    pub(crate) async fn sync_model_lists(&self, now: i64, refetch: Refetch) -> Result<SyncOutcome> {
        let generation = self.model_lists.state().generation.clone();
        self.model_lists
            .sync(
                &self.agent_manager.cloned_provider_manager(),
                None,
                &generation,
                now,
                refetch,
            )
            .await
    }

    pub(crate) async fn poll_model_lists(&self, now: i64, request: SyncRequest) {
        let (providers, generation) = {
            let _reload = self.config_reload.lock().await;
            let providers = self.agent_manager.cloned_provider_manager();
            let state = self.model_lists.state();
            if request == SyncRequest::POLL
                && self.session_store.exclusive()
                && !state
                    .poll_delays(&providers, now)
                    .any(|delay| delay.is_zero())
            {
                return;
            }
            (providers, state.generation.clone())
        };
        let outcome = self
            .model_lists
            .sync(
                &providers,
                None,
                &generation,
                now,
                Refetch::OlderThan(request.max_age),
            )
            .await;
        if !generation.is_cancelled() {
            self.report_model_list_sync(outcome, request.report_failures);
        }
    }

    pub(crate) fn check_lists_models(&self, provider: &ProviderId) -> RuntimeResult<()> {
        let lists = self
            .agent_manager
            .cloned_provider_manager()
            .get_provider(provider)
            .map(|provider| provider.model_list_source().is_some());
        match lists {
            None => Err(RuntimeError::not_found(format!(
                "Provider {provider} is not loaded"
            ))),
            Some(false) => Err(RuntimeError::invalid_argument(format!(
                "Provider {provider} does not list models"
            ))),
            Some(true) => Ok(()),
        }
    }

    pub(crate) async fn load_model_list(&self, provider: ProviderId) -> RuntimeResult<()> {
        let mut finished = {
            let _reload = self.config_reload.lock().await;
            let mut state = self.model_lists.state();
            if self.is_stopping() {
                return Err(RuntimeError::unavailable("Runtime is stopping"));
            }
            self.check_lists_models(&provider)?;
            if state.installed.contains_key(&provider) {
                return Ok(());
            }
            if let Some(load) = state.loads.get(&provider) {
                load.subscribe()
            } else {
                let (load, finished) = broadcast::channel(1);
                state.loads.insert(provider.clone(), load);
                self.model_lists.requested.notify_one();
                if !state.refetching.contains(&provider) {
                    let generation = state.generation.clone();
                    drop(state);
                    let runtime = self.clone();
                    self.spawn_refetch(async move {
                        runtime
                            .fetch_model_list(&provider, generation, Refetch::Missing)
                            .await;
                    });
                }
                finished
            }
        };
        finished.recv().await.map_err(|_closed| {
            RuntimeError::unavailable(if self.is_stopping() {
                "Runtime is stopping"
            } else {
                "Provider configuration changed while loading the model list"
            })
        })?
    }

    pub(crate) fn spawn_model_list_refetch(&self, provider: ProviderId) {
        if let Some(refetch) = self.model_list_refetch(provider) {
            self.spawn_refetch(refetch);
        }
    }

    fn spawn_refetch(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut refetches = self.model_lists.refetches();
        if self.is_stopping() {
            return;
        }
        while refetches.try_join_next().is_some() {}
        refetches.spawn(task);
    }

    pub(crate) async fn stop_model_list_refetches(&self) {
        self.model_lists.state().loads.clear();
        let mut refetches = std::mem::take(&mut *self.model_lists.refetches());
        refetches.shutdown().await;
    }

    #[cfg(test)]
    pub(crate) async fn refetch_model_list(&self, provider: &ProviderId) {
        if let Some(refetch) = self.model_list_refetch(provider.clone()) {
            refetch.await;
        }
    }

    fn model_list_refetch(
        &self,
        provider: ProviderId,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        let mut state = self.model_lists.state();
        if self.is_stopping()
            || state.loads.contains_key(&provider)
            || !state.refetching.insert(provider.clone())
        {
            return None;
        }
        let generation = state.generation.clone();
        drop(state);
        let runtime = self.clone();
        Some(async move {
            runtime
                .fetch_model_list(&provider, generation, Refetch::Always)
                .await;
        })
    }

    async fn fetch_model_list(
        &self,
        provider: &ProviderId,
        generation: CancellationToken,
        mut refetch: Refetch,
    ) {
        let providers = {
            let _reload = self.config_reload.lock().await;
            self.agent_manager.cloned_provider_manager()
        };
        let mut delay = Duration::from_millis(100);
        loop {
            if refetch == Refetch::Missing && !self.model_lists.state().loads.contains_key(provider)
            {
                return;
            }
            let outcome = self
                .model_lists
                .sync(
                    &providers,
                    Some(provider),
                    &generation,
                    unix_millis(),
                    refetch,
                )
                .await;
            let retry = {
                let mut state = self.model_lists.state();
                if generation.is_cancelled() {
                    return;
                }
                if let Err(error) = &outcome {
                    state.finish_load(
                        provider,
                        Err(RuntimeError::unavailable(format!("{error:#}"))),
                    );
                }
                if refetch == Refetch::Always {
                    state.refetching.remove(provider);
                }
                state.loads.contains_key(provider)
            };
            self.report_model_list_sync(outcome, refetch == Refetch::Always);
            if !retry {
                self.model_lists.requested.notify_one();
                break;
            }
            refetch = Refetch::Missing;
            tokio::select! {
                () = generation.cancelled() => break,
                () = tokio::time::sleep(delay) => {}
            }
            delay = (delay * 2).min(Duration::from_secs(1));
        }
    }

    fn report_model_list_sync(&self, outcome: Result<SyncOutcome>, report_failures: bool) {
        match outcome {
            Ok(outcome) => {
                if outcome.changed {
                    self.send_event(Event::ModelsUpdated);
                }
                if report_failures && !outcome.failures.is_empty() {
                    self.send_service_error(ProviderError::ModelCacheRefreshFailed(
                        outcome.failures,
                    ));
                } else {
                    for failure in &outcome.failures {
                        tracing::warn!(provider = %failure.provider_id, error = %failure.message, "Model list refresh failed");
                    }
                }
            }
            Err(error) if report_failures => self.send_service_error(format!("{error:#}")),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "Model list sync failed");
            }
        }
    }

    async fn wait_for_model_list_poll(&self, retry_at: Instant) {
        let (now, delay) = {
            let _reload = self.config_reload.lock().await;
            let providers = self.agent_manager.cloned_provider_manager();
            let retry = retry_at.saturating_duration_since(Instant::now());
            let now = unix_millis();
            let delay = self
                .model_lists
                .state()
                .poll_delays(&providers, now)
                .map(|delay| if delay.is_zero() { retry } else { delay })
                .min();
            (now, delay)
        };
        match delay {
            Some(delay) => sleep_until_poll(delay, now, unix_millis).await,
            None => std::future::pending().await,
        }
    }

    pub(super) async fn next_model_list_request(
        &self,
        shared: &mut Option<Interval>,
    ) -> SyncRequest {
        let retry_at = Instant::now() + POLL_INTERVAL;
        loop {
            let poll = async {
                if self.session_store.exclusive() {
                    self.wait_for_model_list_poll(retry_at).await;
                } else {
                    shared.get_or_insert_with(shared_poll_interval).tick().await;
                }
            };
            let request = tokio::select! {
                () = poll => Some(SyncRequest::POLL),
                () = self.model_lists.requested.notified() => None,
            };
            let requested = self.model_lists.take_request();
            if let Some(request) = request
                .into_iter()
                .chain(requested)
                .reduce(SyncRequest::merge)
            {
                return request;
            }
        }
    }

    pub(crate) fn spawn_model_list_sync(&self) -> JoinHandle<()> {
        let runtime = self.clone();
        tokio::spawn(async move {
            let mut shared = None;
            loop {
                let request = runtime.next_model_list_request(&mut shared).await;
                runtime.poll_model_lists(unix_millis(), request).await;
            }
        })
    }
}

pub(super) async fn sleep_until_poll(delay: Duration, start_ms: i64, now: impl Fn() -> i64 + Send) {
    let start = Instant::now();
    let mut remaining = delay;
    while remaining > WALL_CLOCK_CHECK_INTERVAL {
        tokio::time::sleep(WALL_CLOCK_CHECK_INTERVAL).await;
        let wall_elapsed = Duration::from_millis(now().max(start_ms).abs_diff(start_ms));
        remaining = delay.saturating_sub(start.elapsed().max(wall_elapsed));
    }
    if !remaining.is_zero() {
        tokio::time::sleep(remaining).await;
    }
}

fn shared_poll_interval() -> Interval {
    let mut interval = tokio::time::interval_at(Instant::now() + POLL_INTERVAL, POLL_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

pub(crate) fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default()
}

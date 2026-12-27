//! Bounded-concurrency availability probing (`check_apis`) with TTL cache,
//! in-flight deduplication, pacing, and 429/403 circuit breaker.

use super::luatools::rank_available_sources;
use crate::providers::http;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub(super) const DIRECT_CHECK_APIS_URL: &str = "http://167.235.229.108/check_apis";
pub(super) const DIRECT_CHECK_USER_AGENT: &str = "secretgoonpoon";
const AVAILABILITY_SINGLE_TIMEOUT_SECONDS: u64 = 15;
const AVAILABILITY_BATCH_TIMEOUT_SECONDS: u64 = 8;
const AVAILABILITY_BATCH_CONCURRENCY: usize = 2;
const AVAILABILITY_BATCH_PACING: Duration = Duration::from_millis(150);
const AVAILABILITY_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const AVAILABILITY_COOLDOWN_DEFAULT: Duration = Duration::from_secs(90);
const AVAILABILITY_COOLDOWN_MIN_SECS: u64 = 15;
const AVAILABILITY_COOLDOWN_MAX_SECS: u64 = 300;

type WaiterRx = tokio::sync::watch::Receiver<Option<Option<bool>>>;
type InFlightMap = HashMap<u32, WaiterRx>;

struct ClaimedProbes {
    leaders: Vec<(u32, InFlightGuard)>,
    waiters: Vec<(u32, WaiterRx)>,
    cooldown_skipped: usize,
}

struct ProbeBatchOutcome {
    fresh: Vec<(u32, bool)>,
    fetched: usize,
    available_count: usize,
    cooldown_skipped: usize,
}

struct ProbeTaskConfig {
    client: reqwest::Client,
    semaphore: Arc<Semaphore>,
    endpoint: Arc<String>,
    circuit: Arc<Mutex<CircuitState>>,
    timeout_secs: u64,
    pacing: Duration,
    default_cooldown: Duration,
}

/// Explicit circuit-breaker state for LuaTools `check_apis` probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CircuitState {
    Closed,
    Open { until: Instant },
}

impl CircuitState {
    fn remaining(&mut self, now: Instant) -> Option<Duration> {
        match *self {
            Self::Closed => None,
            Self::Open { until } if until > now => Some(until.duration_since(now)),
            Self::Open { .. } => {
                *self = Self::Closed;
                crate::desk_log_info!(
                    "luatools",
                    "sm=luatools_circuit event=closed from=open to=closed"
                );
                None
            }
        }
    }

    fn trip(&mut self, now: Instant, duration: Duration) {
        let target = now + duration;
        let (event, next_until) = match *self {
            Self::Open { until } if until >= target => ("kept", until),
            Self::Open { .. } => ("extended", target),
            Self::Closed => ("opened", target),
        };
        let prev = match *self {
            Self::Closed => "closed",
            Self::Open { .. } => "open",
        };
        *self = Self::Open { until: next_until };
        crate::desk_log_warn!(
            "luatools",
            "sm=luatools_circuit event={} from={} to=open cooldown_secs={}",
            event,
            prev,
            next_until.saturating_duration_since(now).as_secs()
        );
    }
}

/// Coordinates LuaTools `check_apis` probes with a TTL cache, in-flight
/// request deduplication, bounded concurrency + pacing, and a 429/403
/// circuit breaker so Store enrichment and the Download modal share results
/// without tripping rate limits.
pub(crate) struct AvailabilityProber {
    cache: Mutex<HashMap<u32, (bool, Instant)>>,
    in_flight: Arc<Mutex<InFlightMap>>,
    circuit: Arc<Mutex<CircuitState>>,
    cache_ttl: Duration,
    concurrency: usize,
    batch_pacing: Duration,
    default_cooldown: Duration,
}

/// Ensures an `in_flight` entry is always removed and waiters are always
/// notified even if a leader task aborts or panics.
struct InFlightGuard {
    in_flight: Arc<Mutex<InFlightMap>>,
    app_id: u32,
    tx: Option<tokio::sync::watch::Sender<Option<Option<bool>>>>,
}

impl InFlightGuard {
    fn finish(mut self, result: Option<bool>) {
        if let Ok(mut guard) = self.in_flight.lock() {
            guard.remove(&self.app_id);
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(result));
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            if let Ok(mut guard) = self.in_flight.lock() {
                guard.remove(&self.app_id);
            }
            let _ = tx.send(Some(None));
        }
    }
}

fn parse_retry_after_cooldown(headers: &reqwest::header::HeaderMap, default: Duration) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|secs| {
            Duration::from_secs(secs.clamp(
                AVAILABILITY_COOLDOWN_MIN_SECS,
                AVAILABILITY_COOLDOWN_MAX_SECS,
            ))
        })
        .unwrap_or(default)
}

impl AvailabilityProber {
    pub(crate) fn new(
        cache_ttl: Duration,
        concurrency: usize,
        batch_pacing: Duration,
        default_cooldown: Duration,
    ) -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            circuit: Arc::new(Mutex::new(CircuitState::Closed)),
            cache_ttl,
            concurrency: concurrency.max(1),
            batch_pacing,
            default_cooldown,
        }
    }

    fn cooldown_remaining(circuit: &Mutex<CircuitState>) -> Option<Duration> {
        let mut guard = circuit.lock().ok()?;
        guard.remaining(Instant::now())
    }

    fn trip_cooldown(circuit: &Mutex<CircuitState>, duration: Duration) {
        if let Ok(mut guard) = circuit.lock() {
            guard.trip(Instant::now(), duration);
        }
    }

    fn partition_cached(
        &self,
        unique: Vec<u32>,
        now: Instant,
    ) -> (HashMap<u32, bool>, Vec<u32>, usize) {
        let mut results = HashMap::with_capacity(unique.len());
        let Ok(guard) = self.cache.lock() else {
            return (results, unique, 0);
        };
        let mut need_probe = Vec::new();
        let mut cache_hits = 0usize;
        for app_id in unique {
            let fresh_hit = guard
                .get(&app_id)
                .filter(|(_, fetched_at)| now.duration_since(*fetched_at) < self.cache_ttl);
            if let Some(&(available, _)) = fresh_hit {
                results.insert(app_id, available);
                cache_hits += 1;
            } else {
                need_probe.push(app_id);
            }
        }
        (results, need_probe, cache_hits)
    }

    fn claim_leaders(&self, need_probe: Vec<u32>) -> ClaimedProbes {
        let mut waiters = Vec::new();
        let mut leaders = Vec::new();
        let mut cooldown_skipped = 0usize;

        for app_id in need_probe {
            // Check already in-flight first so waiters can join active leaders
            // even if a cooldown tripped mid-batch.
            if let Some(rx) = self
                .in_flight
                .lock()
                .ok()
                .and_then(|g| g.get(&app_id).cloned())
            {
                waiters.push((app_id, rx));
                continue;
            }
            if Self::cooldown_remaining(&self.circuit).is_some() {
                cooldown_skipped += 1;
                continue;
            }
            // Double-checked insert under the in_flight lock.
            let Ok(mut guard) = self.in_flight.lock() else {
                continue;
            };
            if let Some(rx) = guard.get(&app_id) {
                waiters.push((app_id, rx.clone()));
                continue;
            }
            let (tx, rx) = tokio::sync::watch::channel(None);
            guard.insert(app_id, rx);
            leaders.push((
                app_id,
                InFlightGuard {
                    in_flight: Arc::clone(&self.in_flight),
                    app_id,
                    tx: Some(tx),
                },
            ));
        }

        ClaimedProbes {
            leaders,
            waiters,
            cooldown_skipped,
        }
    }

    async fn execute_probes(
        &self,
        endpoint_url: &str,
        leaders: Vec<(u32, InFlightGuard)>,
    ) -> ProbeBatchOutcome {
        let leader_count = leaders.len();
        if leader_count == 0 {
            return ProbeBatchOutcome {
                fresh: Vec::new(),
                fetched: 0,
                available_count: 0,
                cooldown_skipped: 0,
            };
        }

        let timeout_secs = if leader_count == 1 {
            AVAILABILITY_SINGLE_TIMEOUT_SECONDS
        } else {
            AVAILABILITY_BATCH_TIMEOUT_SECONDS
        };
        let client = http::shared_client(timeout_secs);
        let semaphore = Arc::new(Semaphore::new(self.concurrency));
        let endpoint = Arc::new(endpoint_url.to_string());
        let mut tasks = JoinSet::new();

        for (idx, (app_id, guard)) in leaders.into_iter().enumerate() {
            let cfg = ProbeTaskConfig {
                client: client.clone(),
                semaphore: Arc::clone(&semaphore),
                endpoint: Arc::clone(&endpoint),
                circuit: Arc::clone(&self.circuit),
                timeout_secs,
                pacing: if leader_count > 1 && idx > 0 {
                    self.batch_pacing
                } else {
                    Duration::ZERO
                },
                default_cooldown: self.default_cooldown,
            };
            tasks.spawn(probe_single_app(app_id, guard, cfg));
        }

        let mut outcome = ProbeBatchOutcome {
            fresh: Vec::new(),
            fetched: 0,
            available_count: 0,
            cooldown_skipped: 0,
        };
        while let Some(joined) = tasks.join_next().await {
            let Ok((app_id, available, skipped)) = joined else {
                continue;
            };
            if skipped {
                outcome.cooldown_skipped += 1;
            } else if let Some(available) = available {
                outcome.fetched += 1;
                if available {
                    outcome.available_count += 1;
                }
                outcome.fresh.push((app_id, available));
            }
        }
        outcome
    }

    async fn collect_results(
        &self,
        results: &mut HashMap<u32, bool>,
        fresh: Vec<(u32, bool)>,
        waiters: Vec<(u32, WaiterRx)>,
    ) {
        if !fresh.is_empty() {
            let stamped = Instant::now();
            if let Ok(mut guard) = self.cache.lock() {
                for &(app_id, available) in &fresh {
                    guard.insert(app_id, (available, stamped));
                }
            }
            for (app_id, available) in fresh {
                results.insert(app_id, available);
            }
        }

        for (app_id, mut rx) in waiters {
            let Ok(value) = rx.wait_for(|v| v.is_some()).await else {
                continue;
            };
            if let Some(Some(available)) = *value {
                results.insert(app_id, available);
            }
        }
    }

    pub(crate) async fn check_bulk(
        &self,
        endpoint_url: &str,
        app_ids: Vec<u32>,
    ) -> HashMap<u32, bool> {
        let started = Instant::now();
        let mut unique: Vec<u32> = app_ids.into_iter().filter(|&id| id > 0).collect();
        unique.sort_unstable();
        unique.dedup();
        if unique.is_empty() {
            return HashMap::new();
        }
        let requested = unique.len();

        let (mut results, need_probe, cache_hits) = self.partition_cached(unique, Instant::now());
        if need_probe.is_empty() {
            crate::desk_log_debug!(
                "luatools",
                "Availability probe requested={} cache_hits={} elapsed_ms={}",
                requested,
                cache_hits,
                started.elapsed().as_millis()
            );
            return results;
        }

        let ClaimedProbes {
            leaders,
            waiters,
            mut cooldown_skipped,
        } = self.claim_leaders(need_probe);
        let inflight_hits = waiters.len();
        let batch = self.execute_probes(endpoint_url, leaders).await;
        cooldown_skipped += batch.cooldown_skipped;

        self.collect_results(&mut results, batch.fresh, waiters)
            .await;

        if batch.fetched > 0 || cooldown_skipped > 0 || inflight_hits > 0 {
            crate::desk_log_info!(
                "luatools",
                "Availability probe requested={} cache_hits={} inflight_hits={} fetched={} available={} cooldown_skipped={} elapsed_ms={}",
                requested,
                cache_hits,
                inflight_hits,
                batch.fetched,
                batch.available_count,
                cooldown_skipped,
                started.elapsed().as_millis()
            );
        }

        results
    }
}

async fn probe_single_app(
    app_id: u32,
    guard: InFlightGuard,
    cfg: ProbeTaskConfig,
) -> (u32, Option<bool>, bool) {
    let Ok(_permit) = cfg.semaphore.acquire_owned().await else {
        guard.finish(None);
        return (app_id, None, false);
    };
    if AvailabilityProber::cooldown_remaining(&cfg.circuit).is_some() {
        guard.finish(None);
        return (app_id, None, true);
    }
    if !cfg.pacing.is_zero() {
        tokio::time::sleep(cfg.pacing).await;
        if AvailabilityProber::cooldown_remaining(&cfg.circuit).is_some() {
            guard.finish(None);
            return (app_id, None, true);
        }
    }

    let response = match cfg
        .client
        .get(cfg.endpoint.as_str())
        .header(reqwest::header::USER_AGENT, DIRECT_CHECK_USER_AGENT)
        .query(&[("appid", app_id)])
        .timeout(Duration::from_secs(cfg.timeout_secs))
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            crate::desk_log_debug!(
                "luatools",
                "check_apis request failed app_id={}: {}",
                app_id,
                err
            );
            guard.finish(None);
            return (app_id, None, false);
        }
    };

    let status = response.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status == reqwest::StatusCode::FORBIDDEN
    {
        let cooldown = parse_retry_after_cooldown(response.headers(), cfg.default_cooldown);
        AvailabilityProber::trip_cooldown(&cfg.circuit, cooldown);
        crate::desk_log_warn!(
            "luatools",
            "check_apis circuit breaker tripped: HTTP {} app_id={} cooldown_secs={}",
            status.as_u16(),
            app_id,
            cooldown.as_secs()
        );
        guard.finish(None);
        return (app_id, None, false);
    }
    if !status.is_success() {
        crate::desk_log_debug!(
            "luatools",
            "check_apis non-success HTTP {} app_id={}",
            status.as_u16(),
            app_id
        );
        guard.finish(None);
        return (app_id, None, false);
    }

    let available = match response.json::<HashMap<String, String>>().await {
        Ok(statuses) => Some(!rank_available_sources(&statuses).is_empty()),
        Err(err) => {
            crate::desk_log_debug!(
                "luatools",
                "check_apis JSON parse failed app_id={}: {}",
                app_id,
                err
            );
            None
        }
    };
    guard.finish(available);
    (app_id, available, false)
}

fn availability_prober() -> &'static AvailabilityProber {
    static PROBER: OnceLock<AvailabilityProber> = OnceLock::new();
    PROBER.get_or_init(|| {
        AvailabilityProber::new(
            AVAILABILITY_CACHE_TTL,
            AVAILABILITY_BATCH_CONCURRENCY,
            AVAILABILITY_BATCH_PACING,
            AVAILABILITY_COOLDOWN_DEFAULT,
        )
    })
}

/// Checks LuaTools source availability for a batch of AppIDs via the direct
/// unauthenticated `check_apis` endpoint with bounded concurrency, pacing,
/// in-flight deduplication, a 429/403 circuit breaker, and a 15-minute
/// in-memory session cache.
pub async fn check_availability_bulk(app_ids: Vec<u32>) -> HashMap<u32, bool> {
    availability_prober()
        .check_bulk(DIRECT_CHECK_APIS_URL, app_ids)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn availability_prober_trips_circuit_breaker_on_429_and_skips_remaining() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let resp = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let prober = AvailabilityProber::new(
            Duration::from_secs(60),
            1,
            Duration::from_millis(0),
            Duration::from_secs(60),
        );
        let url = format!("http://{addr}/check_apis");
        let results = prober.check_bulk(&url, vec![100, 101, 102, 103, 104]).await;
        assert!(results.is_empty());
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "circuit breaker should abort remaining probes after first 429"
        );
        // Subsequent call while cooldown is active must also make 0 HTTP calls.
        let results2 = prober.check_bulk(&url, vec![200, 201]).await;
        assert!(results2.is_empty());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn availability_prober_deduplicates_concurrent_inflight_and_caches() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                tokio::time::sleep(Duration::from_millis(80)).await;
                let body = r#"{"Luie":"available"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let prober = Arc::new(AvailabilityProber::new(
            Duration::from_secs(60),
            2,
            Duration::from_millis(0),
            Duration::from_secs(60),
        ));
        let url = format!("http://{addr}/check_apis");
        let (r1, r2) = tokio::join!(
            prober.check_bulk(&url, vec![5586510]),
            prober.check_bulk(&url, vec![5586510]),
        );
        assert_eq!(r1.get(&5586510), Some(&true));
        assert_eq!(r2.get(&5586510), Some(&true));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "concurrent requests for the same app_id must collapse to 1 HTTP call"
        );

        // Cached hit must make 0 additional HTTP calls.
        let r3 = prober.check_bulk(&url, vec![5586510]).await;
        assert_eq!(r3.get(&5586510), Some(&true));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[test]
    fn circuit_state_transitions_closed_open_extended_and_back_to_closed() {
        let t0 = Instant::now();
        let mut circuit = CircuitState::Closed;
        assert!(circuit.remaining(t0).is_none());

        circuit.trip(t0, Duration::from_secs(10));
        assert_eq!(circuit.remaining(t0), Some(Duration::from_secs(10)));

        // Shorter trip must not shorten an active cooldown.
        circuit.trip(t0 + Duration::from_secs(2), Duration::from_secs(3));
        assert_eq!(
            circuit.remaining(t0 + Duration::from_secs(2)),
            Some(Duration::from_secs(8))
        );

        // Longer trip extends the cooldown.
        circuit.trip(t0 + Duration::from_secs(2), Duration::from_secs(20));
        assert_eq!(
            circuit.remaining(t0 + Duration::from_secs(2)),
            Some(Duration::from_secs(20))
        );

        // Once expired, remaining transitions back to Closed.
        assert!(circuit.remaining(t0 + Duration::from_secs(25)).is_none());
        assert_eq!(circuit, CircuitState::Closed);
    }
}

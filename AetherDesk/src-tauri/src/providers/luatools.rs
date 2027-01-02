use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::manifest::identity::verify_manifest_bytes;
use crate::manifest::package::{ManifestPackage, ManifestPackageExtractor, ManifestPackageFile};
use crate::manifest::pins::DepotManifestPin;
use crate::manifest::resolver::manifest_file_name;
use crate::providers::http;
use crate::providers::luatools_auth::{LuaToolsAuth, SUPABASE_ANON_KEY, SUPABASE_URL};

const API_BASE_URL: &str = "https://lua.tools";
const DIRECT_CHECK_APIS_URL: &str = "http://167.235.229.108/check_apis";
const DIRECT_CHECK_USER_AGENT: &str = "secretgoonpoon";
const SOURCE_CHECK_TIMEOUT_SECONDS: u64 = 30;
const AVAILABILITY_SINGLE_TIMEOUT_SECONDS: u64 = 15;
const AVAILABILITY_BATCH_TIMEOUT_SECONDS: u64 = 8;
const AVAILABILITY_BATCH_CONCURRENCY: usize = 2;
const AVAILABILITY_BATCH_PACING: Duration = Duration::from_millis(150);
const AVAILABILITY_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const AVAILABILITY_COOLDOWN_DEFAULT: Duration = Duration::from_secs(90);
const AVAILABILITY_COOLDOWN_MIN_SECS: u64 = 15;
const AVAILABILITY_COOLDOWN_MAX_SECS: u64 = 300;
const USAGE_TIMEOUT_SECONDS: u64 = 10;
pub const DAILY_DOWNLOAD_LIMIT: u32 = 25;
const PUBLIC_MANIFEST_BASE_URL: &str = "https://manifest.luastools.xyz/m";
/// Cloudflare WAF on `manifest.luastools.xyz` allowlists only the OpenSteamTool
/// user-agent and rejects all other clients with HTTP 403 Forbidden.
const PUBLIC_MANIFEST_USER_AGENT: &str = "OpenSteamTool/1.0";
const PUBLIC_MANIFEST_TIMEOUT_SECONDS: u64 = 15;
const DOWNLOAD_TIMEOUT_SECONDS: u64 = 5 * 60;
/// Per-request budget of the per-depot manifest endpoint: one manifest is a
/// few hundred KB at most, and the calls run concurrently.
const DEPOT_MANIFEST_TIMEOUT_SECONDS: u64 = 60;
/// Concurrent per-depot manifest requests. lua.tools allows 120 of these per
/// 10 minutes per user (cache misses only); a large game is ~20 depots, so a
/// small fan-out keeps a full completion well under a minute without ever
/// looking like a burst.
const DEPOT_MANIFEST_CONCURRENCY: usize = 3;

type InFlightMap = HashMap<u32, tokio::sync::watch::Receiver<Option<Option<bool>>>>;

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

        let now = Instant::now();
        let mut results = HashMap::with_capacity(requested);
        let mut need_probe = Vec::new();
        let mut cache_hits = 0usize;
        if let Ok(guard) = self.cache.lock() {
            for app_id in unique {
                if let Some(&(available, fetched_at)) = guard.get(&app_id) {
                    if now.duration_since(fetched_at) < self.cache_ttl {
                        results.insert(app_id, available);
                        cache_hits += 1;
                        continue;
                    }
                }
                need_probe.push(app_id);
            }
        } else {
            need_probe = unique;
        }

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

        let mut waiters: Vec<(u32, tokio::sync::watch::Receiver<Option<Option<bool>>>)> =
            Vec::new();
        let mut leaders: Vec<(u32, InFlightGuard)> = Vec::new();
        let mut cooldown_skipped = 0usize;

        for app_id in need_probe {
            // Check already in-flight first so waiters can join active leaders
            // even if a cooldown tripped mid-batch.
            if let Ok(guard) = self.in_flight.lock() {
                if let Some(rx) = guard.get(&app_id) {
                    waiters.push((app_id, rx.clone()));
                    continue;
                }
            }
            if Self::cooldown_remaining(&self.circuit).is_some() {
                cooldown_skipped += 1;
                continue;
            }
            // Double-checked insert under the in_flight lock.
            if let Ok(mut guard) = self.in_flight.lock() {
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
        }

        let inflight_hits = waiters.len();
        let leader_count = leaders.len();
        let mut fetched = 0usize;
        let mut available_count = 0usize;

        if leader_count > 0 {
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
                let client = client.clone();
                let semaphore = Arc::clone(&semaphore);
                let endpoint = Arc::clone(&endpoint);
                let circuit = Arc::clone(&self.circuit);
                let pacing = if leader_count > 1 && idx > 0 {
                    self.batch_pacing
                } else {
                    Duration::ZERO
                };
                let default_cooldown = self.default_cooldown;

                tasks.spawn(async move {
                    let Ok(_permit) = semaphore.acquire_owned().await else {
                        guard.finish(None);
                        return (app_id, None, false);
                    };
                    if Self::cooldown_remaining(&circuit).is_some() {
                        guard.finish(None);
                        return (app_id, None, true);
                    }
                    if !pacing.is_zero() {
                        tokio::time::sleep(pacing).await;
                        if Self::cooldown_remaining(&circuit).is_some() {
                            guard.finish(None);
                            return (app_id, None, true);
                        }
                    }

                    let response = match client
                        .get(endpoint.as_str())
                        .header(reqwest::header::USER_AGENT, DIRECT_CHECK_USER_AGENT)
                        .query(&[("appid", app_id)])
                        .timeout(Duration::from_secs(timeout_secs))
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
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS
                        || status == reqwest::StatusCode::FORBIDDEN
                    {
                        let cooldown =
                            parse_retry_after_cooldown(response.headers(), default_cooldown);
                        Self::trip_cooldown(&circuit, cooldown);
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
                });
            }

            let mut fresh = Vec::new();
            while let Some(joined) = tasks.join_next().await {
                if let Ok((app_id, outcome, skipped)) = joined {
                    if skipped {
                        cooldown_skipped += 1;
                    } else if let Some(available) = outcome {
                        fetched += 1;
                        if available {
                            available_count += 1;
                        }
                        results.insert(app_id, available);
                        fresh.push((app_id, available));
                    }
                }
            }

            if !fresh.is_empty() {
                let stamped = Instant::now();
                if let Ok(mut guard) = self.cache.lock() {
                    for (app_id, available) in fresh {
                        guard.insert(app_id, (available, stamped));
                    }
                }
            }
        }

        for (app_id, mut rx) in waiters {
            if let Ok(value) = rx.wait_for(|v| v.is_some()).await {
                if let Some(Some(available)) = *value {
                    results.insert(app_id, available);
                }
            }
        }

        if fetched > 0 || cooldown_skipped > 0 || inflight_hits > 0 {
            crate::desk_log_info!(
                "luatools",
                "Availability probe requested={} cache_hits={} inflight_hits={} fetched={} available={} cooldown_skipped={} elapsed_ms={}",
                requested,
                cache_hits,
                inflight_hits,
                fetched,
                available_count,
                cooldown_skipped,
                started.elapsed().as_millis()
            );
        }

        results
    }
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

/// Fetches a raw `.manifest` from the public LuaTools mirror
/// (`GET https://manifest.luastools.xyz/m/{depot_id}/{manifest_gid}`) without
/// requiring authentication or consuming Hubcap quota.
///
/// Returns `Ok(Some(bytes))` when the payload passes binary protobuf identity
/// validation for `(depot_id, manifest_gid)`, `Ok(None)` on HTTP 404, and
/// `Err(...)` on transport/server/validation errors so callers can log and fall
/// back cleanly to Hubcap.
pub async fn fetch_public_manifest(
    depot_id: u32,
    manifest_gid: u64,
) -> Result<Option<Vec<u8>>, String> {
    fetch_public_manifest_from(PUBLIC_MANIFEST_BASE_URL, depot_id, manifest_gid).await
}

pub(crate) async fn fetch_public_manifest_from(
    base_url: &str,
    depot_id: u32,
    manifest_gid: u64,
) -> Result<Option<Vec<u8>>, String> {
    if depot_id == 0 || manifest_gid == 0 {
        return Ok(None);
    }
    let client = http::shared_client(PUBLIC_MANIFEST_TIMEOUT_SECONDS);
    let url = format!("{base_url}/{depot_id}/{manifest_gid}");
    let response = client
        .get(&url)
        .header(reqwest::header::USER_AGENT, PUBLIC_MANIFEST_USER_AGENT)
        .timeout(Duration::from_secs(PUBLIC_MANIFEST_TIMEOUT_SECONDS))
        .send()
        .await
        .map_err(|error| format!("LuaTools public mirror request failed: {error}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(format!(
            "LuaTools public mirror returned HTTP {status} for {depot_id}_{manifest_gid}"
        ));
    }
    let bytes = http::read_bytes_capped(
        response,
        http::MAX_PROVIDER_PACKAGE_BYTES,
        "luatools_public_mirror",
    )
    .await
    .map_err(|error| {
        format!("Could not read LuaTools public mirror body for {depot_id}_{manifest_gid}: {error}")
    })?;
    if bytes.is_empty() {
        return Ok(None);
    }
    let verified =
        verify_manifest_bytes(bytes.as_ref(), depot_id, manifest_gid).map_err(|err| {
            format!("LuaTools public mirror invalid manifest for {depot_id}_{manifest_gid}: {err}")
        })?;
    Ok(Some(verified))
}

/// LuaTools is an authenticated source aggregator. Availability is discovered
/// from its manifest backend; downloads use the user's own LuaTools Supabase
/// session and therefore count against that account's server-side allowance.
#[derive(Clone)]
pub struct LuaToolsClient {
    auth: Arc<LuaToolsAuth>,
    client: reqwest::Client,
}

/// Live daily download usage and supporter tier for the signed-in LuaTools account.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LuaToolsUsage {
    pub signed_in: bool,
    pub usage: u32,
    pub limit: u32,
    pub is_supporter: bool,
}

impl LuaToolsUsage {
    pub fn signed_out() -> Self {
        Self {
            signed_in: false,
            usage: 0,
            limit: DAILY_DOWNLOAD_LIMIT,
            is_supporter: false,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SupporterStatusResponse {
    #[serde(default)]
    is_supporter: bool,
}

/// Formats the UTC midnight boundary (`YYYY-MM-DDT00:00:00Z`) for `unix_secs`
/// using Howard Hinnant's civil-from-days algorithm (no external chrono crate).
pub(crate) fn today_utc_iso_start(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T00:00:00Z")
}

/// Parses the total row count from PostgREST's `Content-Range` header
/// (e.g. `"0-3/4"` -> `Some(4)`, `"*/0"` -> `Some(0)`).
pub(crate) fn parse_content_range_total(header: &str) -> Option<u32> {
    let (_, total) = header.split_once('/')?;
    total.trim().parse::<u32>().ok()
}

/// Outcome of [`LuaToolsClient::complete_manifests`].
#[derive(Debug, Default)]
pub struct LuaToolsCompletion {
    /// Verified `<depot>_<gid>.manifest` files fetched from LuaTools, ready to
    /// be installed together with the Lua.
    pub fetched: Vec<ManifestPackageFile>,
    /// Pins LuaTools could not serve, with the provider's reason. Callers
    /// decide whether another provider may complete them.
    pub failed: Vec<(DepotManifestPin, String)>,
}

impl LuaToolsClient {
    pub fn new() -> Self {
        Self {
            auth: Arc::new(LuaToolsAuth::new()),
            client: http::shared_client(DOWNLOAD_TIMEOUT_SECONDS),
        }
    }

    /// Sources lua.tools currently reports as `available` for `app_id`, best
    /// first (see [`rank_available_sources`]). Errors when there is none.
    pub async fn available_sources(&self, app_id: u32) -> Result<Vec<String>, String> {
        let access_token = self.auth.valid_access_token().await?;
        let statuses = self.source_statuses(app_id, &access_token).await?;
        let ranked = rank_available_sources(&statuses);
        crate::desk_log_debug!(
            "luatools",
            "Source check for {} -> {:?} (ranked: {:?})",
            crate::core::logger::format_appid(app_id),
            statuses,
            ranked
        );
        if ranked.is_empty() {
            return Err(format!(
                "LuaTools does not have this game (App ID {app_id})"
            ));
        }
        Ok(ranked)
    }

    /// `GET /api/manifest/download?appid=…&source=…[&game_name=…]`
    ///
    /// The endpoint answers with `<appid>.zip` (Lua + `.manifest` files) for
    /// the sources that archive manifests, or with a bare pinned Lua for the
    /// ones that only mirror the entitlement file (e.g. Luie). The payload
    /// bytes decide the format, never the filename. `game_name` is the same
    /// optional hint the official client sends: it only feeds the account's
    /// download history on the server, so it is passed when known and skipped
    /// otherwise. Every call counts against the account's daily allowance.
    pub async fn download_lua_package_from(
        &self,
        app_id: u32,
        source: &str,
        game_name: Option<&str>,
    ) -> Result<ManifestPackage, String> {
        let access_token = self.auth.valid_access_token().await?;
        let mut query: Vec<(&str, String)> = vec![
            ("appid", app_id.to_string()),
            ("source", source.to_string()),
        ];
        if let Some(name) = game_name.map(str::trim).filter(|name| !name.is_empty()) {
            query.push(("game_name", name.chars().take(200).collect()));
        }
        let response = self
            .client
            .get(format!("{API_BASE_URL}/api/manifest/download"))
            .bearer_auth(access_token)
            .query(&query)
            .send()
            .await
            .map_err(|e| format!("LuaTools download failed: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(format!(
                    "LuaTools ({source}) does not have this game (App ID {app_id})"
                ));
            }
            let detail = response.text().await.unwrap_or_default();
            return Err(format!(
                "LuaTools source {source} returned HTTP {status}: {}",
                describe_api_error(status, &detail)
            ));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("unknown")
            .to_string();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| format!("Could not read the LuaTools download: {e}"))?;
        crate::desk_log_info!(
            "luatools",
            "Downloaded LuaTools package for {} from source '{}' ({} bytes, content-type={})",
            crate::core::logger::format_appid(app_id),
            source,
            bytes.len(),
            content_type
        );
        ManifestPackageExtractor::from_provider_bytes(app_id, bytes.as_ref())
    }

    /// `GET /api/givemethemanifestpunk/{depot_id}/{manifest_id}`
    ///
    /// One depot's raw `.manifest` by id. Same Bearer session as the package
    /// download but a different budget on the server: it writes no history
    /// row and does not consume the 25/day package allowance (it is limited
    /// to 120 requests per 10 minutes per user, cache misses only). The body
    /// is raw manifest bytes on 200 — occasionally wrapped in a ZIP with a
    /// single entry — and a JSON error otherwise. The bytes are verified
    /// against the requested depot/GID before they are returned, so a wrong
    /// or corrupt file can never be published into depotcache.
    ///
    /// Takes the access token from the caller: [`Self::complete_manifests`]
    /// runs several of these concurrently and they must share ONE session
    /// check/refresh (Supabase refresh tokens are single-use, so racing
    /// refreshes would sign the user out).
    async fn download_depot_manifest(
        &self,
        pin: &DepotManifestPin,
        access_token: &str,
    ) -> Result<Vec<u8>, String> {
        let manifest_gid: u64 = pin.manifest_id.trim().parse().map_err(|_| {
            format!(
                "Invalid manifest id '{}' for depot {}",
                pin.manifest_id, pin.depot_id
            )
        })?;
        if pin.depot_id == 0 || manifest_gid == 0 {
            return Err(
                "Depot manifest fetch requires a valid depot ID and manifest ID.".to_string(),
            );
        }
        let response = self
            .client
            .get(format!(
                "{API_BASE_URL}/api/givemethemanifestpunk/{}/{}",
                pin.depot_id, manifest_gid
            ))
            .bearer_auth(access_token)
            .timeout(Duration::from_secs(DEPOT_MANIFEST_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("LuaTools manifest request failed: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            return Err(format!(
                "LuaTools returned HTTP {status} for manifest {}_{}: {}",
                pin.depot_id,
                manifest_gid,
                describe_api_error(status, &detail)
            ));
        }
        let bytes = http::read_bytes_capped(
            response,
            http::MAX_PROVIDER_PACKAGE_BYTES,
            "luatools_manifest",
        )
        .await
        .map_err(|e| {
            format!(
                "Could not read LuaTools manifest {}_{}: {e}",
                pin.depot_id, manifest_gid
            )
        })?;
        if bytes.is_empty() {
            return Err(format!(
                "LuaTools returned an empty body for manifest {}_{}",
                pin.depot_id, manifest_gid
            ));
        }
        verify_manifest_bytes(bytes.as_ref(), pin.depot_id, manifest_gid).map_err(|error| {
            format!(
                "LuaTools manifest {}_{}: {error}",
                pin.depot_id, manifest_gid
            )
        })
    }

    /// Fetches the given pins one by one through the per-depot endpoint
    /// (bounded concurrency) and returns the verified files plus the pins that
    /// could not be served. Never fails as a whole: a single poisoned depot
    /// must not hide the manifests that did arrive.
    pub async fn complete_manifests(
        &self,
        app_id: u32,
        pins: &[DepotManifestPin],
    ) -> LuaToolsCompletion {
        let mut completion = LuaToolsCompletion::default();
        if pins.is_empty() {
            return completion;
        }
        crate::desk_log_info!(
            "luatools",
            "Completing {} manifest(s) for {} through the LuaTools per-depot endpoint",
            pins.len(),
            crate::core::logger::format_appid(app_id)
        );
        // One session check/refresh for the whole batch (see
        // `download_depot_manifest`).
        let access_token = match self.auth.valid_access_token().await {
            Ok(token) => Arc::new(token),
            Err(error) => {
                completion.failed = pins
                    .iter()
                    .cloned()
                    .map(|pin| (pin, error.clone()))
                    .collect();
                return completion;
            }
        };
        for wave in pins.chunks(DEPOT_MANIFEST_CONCURRENCY) {
            let mut tasks = tokio::task::JoinSet::new();
            for pin in wave {
                let client = self.clone();
                let pin = pin.clone();
                let access_token = Arc::clone(&access_token);
                tasks.spawn(async move {
                    let result = client
                        .download_depot_manifest(&pin, access_token.as_str())
                        .await;
                    (pin, result)
                });
            }
            while let Some(joined) = tasks.join_next().await {
                let (pin, result) = match joined {
                    Ok(pair) => pair,
                    Err(error) => {
                        crate::desk_log_warn!(
                            "luatools",
                            "Depot manifest task failed to run for {}: {}",
                            crate::core::logger::format_appid(app_id),
                            error
                        );
                        continue;
                    }
                };
                match result {
                    Ok(bytes) => {
                        crate::desk_log_info!(
                            "luatools",
                            "Fetched manifest {}_{} for {} ({} bytes)",
                            pin.depot_id,
                            pin.manifest_id,
                            crate::core::logger::format_appid(app_id),
                            bytes.len()
                        );
                        completion.fetched.push(ManifestPackageFile {
                            file_name: manifest_file_name(&pin),
                            bytes,
                        });
                    }
                    Err(error) => {
                        crate::desk_log_warn!(
                            "luatools",
                            "Manifest {}_{} for {} not served by LuaTools: {}",
                            pin.depot_id,
                            pin.manifest_id,
                            crate::core::logger::format_appid(app_id),
                            error
                        );
                        completion.failed.push((pin, error));
                    }
                }
            }
        }
        // Deterministic order for logs, backups and the install step.
        completion
            .fetched
            .sort_by(|a, b| a.file_name.cmp(&b.file_name));
        completion.failed.sort_by(|(a, _), (b, _)| {
            (a.depot_id, &a.manifest_id).cmp(&(b.depot_id, &b.manifest_id))
        });
        completion
    }

    /// `GET /api/dlc/info?appid={dlc_id}&base={base_app_id}`
    ///
    /// Probes lua.tools for depot decryption-key availability on a single DLC.
    /// Does not consume the daily download quota.
    pub async fn fetch_dlc_info(
        &self,
        dlc_id: u32,
        base_app_id: u32,
    ) -> Result<LuaToolsDlcInfo, String> {
        let access_token = self.auth.valid_access_token().await?;
        let response = self
            .client
            .get(format!("{API_BASE_URL}/api/dlc/info"))
            .bearer_auth(access_token)
            .query(&[
                ("appid", dlc_id.to_string()),
                ("base", base_app_id.to_string()),
            ])
            .timeout(Duration::from_secs(SOURCE_CHECK_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("LuaTools DLC info request failed: {e}"))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| format!("Could not read LuaTools DLC info response: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "LuaTools DLC info returned HTTP {status}: {}",
                describe_api_error(status, &body)
            ));
        }
        parse_dlc_info_json(&body)
    }

    /// `GET /api/dlc/generate?appid={dlc_id}&base={base_app_id}[&game_name={name}]`
    ///
    /// Generates and downloads a single DLC `.lua` (or ZIP containing `.lua` +
    /// `.manifest` files). Counts against the user's daily LuaTools quota.
    pub async fn download_dlc_package(
        &self,
        dlc_id: u32,
        base_app_id: u32,
        game_name: Option<&str>,
    ) -> Result<ManifestPackage, String> {
        let access_token = self.auth.valid_access_token().await?;
        let mut query: Vec<(&str, String)> = vec![
            ("appid", dlc_id.to_string()),
            ("base", base_app_id.to_string()),
        ];
        if let Some(name) = game_name.map(str::trim).filter(|name| !name.is_empty()) {
            query.push(("game_name", name.chars().take(200).collect()));
        }
        let response = self
            .client
            .get(format!("{API_BASE_URL}/api/dlc/generate"))
            .bearer_auth(access_token)
            .query(&query)
            .send()
            .await
            .map_err(|e| format!("LuaTools DLC generate failed: {e}"))?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            return Err(format!(
                "LuaTools DLC generate returned HTTP {status}: {}",
                describe_api_error(status, &detail)
            ));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|e| format!("Could not read LuaTools DLC package: {e}"))?;
        crate::desk_log_info!(
            "luatools",
            "Downloaded LuaTools DLC package for {} (base {}) ({} bytes)",
            crate::core::logger::format_appid(dlc_id),
            crate::core::logger::format_appid(base_app_id),
            bytes.len()
        );
        ManifestPackageExtractor::from_provider_bytes(dlc_id, bytes.as_ref())
    }

    /// `GET /api/denuvo/fixes?appid={app_id}` (public, no auth required).
    ///
    /// Returns `Ok(None)` when LuaTools has no fixes listed for `app_id` (HTTP 404).
    pub async fn fetch_denuvo_fixes(
        &self,
        app_id: u32,
    ) -> Result<Option<LuaToolsFixesResponse>, String> {
        self.fetch_denuvo_fixes_from(API_BASE_URL, app_id).await
    }

    pub(crate) async fn fetch_denuvo_fixes_from(
        &self,
        base_url: &str,
        app_id: u32,
    ) -> Result<Option<LuaToolsFixesResponse>, String> {
        crate::desk_log_debug!(
            "luatools_fixes",
            "Fetching LuaTools fixes for {}",
            crate::core::logger::format_appid(app_id)
        );
        let response = self
            .client
            .get(format!("{base_url}/api/denuvo/fixes"))
            .query(&[("appid", app_id.to_string())])
            .timeout(Duration::from_secs(SOURCE_CHECK_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("LuaTools fixes request failed: {e}"))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            crate::desk_log_info!(
                "luatools_fixes",
                "No LuaTools fixes listed for {} (HTTP 404)",
                crate::core::logger::format_appid(app_id)
            );
            return Ok(None);
        }
        let body = response
            .text()
            .await
            .map_err(|e| format!("Could not read LuaTools fixes response: {e}"))?;
        if !status.is_success() {
            let detail = describe_api_error(status, &body);
            crate::desk_log_warn!(
                "luatools_fixes",
                "LuaTools fixes request failed for {}: HTTP {} ({})",
                crate::core::logger::format_appid(app_id),
                status,
                detail
            );
            return Err(format!("LuaTools fixes returned HTTP {status}: {detail}"));
        }
        let parsed = parse_denuvo_fixes_json(&body)?;
        crate::desk_log_info!(
            "luatools_fixes",
            "Loaded {} LuaTools fix(es) for {}",
            parsed.fixes.len(),
            crate::core::logger::format_appid(app_id)
        );
        Ok(Some(parsed))
    }

    /// `GET /api/denuvo/download?fix={fix_id}&slot={slot}` (auth required,
    /// counts toward the 25/day limit).
    ///
    /// Step 1 requests a short-lived signed R2 URL with the Bearer token.
    /// Step 2 downloads the raw bytes from the signed URL without an
    /// `Authorization` header (R2 rejects extra auth headers on presigned URLs).
    pub async fn download_denuvo_slot(&self, fix_id: &str, slot: &str) -> Result<Vec<u8>, String> {
        let access_token = self.auth.valid_access_token().await?;
        self.download_denuvo_slot_from(API_BASE_URL, fix_id, slot, &access_token)
            .await
    }

    pub(crate) async fn download_denuvo_slot_from(
        &self,
        base_url: &str,
        fix_id: &str,
        slot: &str,
        access_token: &str,
    ) -> Result<Vec<u8>, String> {
        if slot != "fix" && slot != "manifest" {
            return Err(format!("Unsupported LuaTools fix slot: '{slot}'"));
        }
        let fix_id = fix_id.trim();
        if fix_id.is_empty() {
            return Err("LuaTools fix id is empty.".to_string());
        }

        crate::desk_log_info!(
            "luatools_fixes",
            "Requesting signed download URL for fix_id='{}' slot='{}'",
            fix_id,
            slot
        );
        let response = self
            .client
            .get(format!("{base_url}/api/denuvo/download"))
            .bearer_auth(access_token)
            .query(&[("fix", fix_id), ("slot", slot)])
            .timeout(Duration::from_secs(SOURCE_CHECK_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("LuaTools fix download request failed: {e}"))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| format!("Could not read LuaTools fix download response: {e}"))?;
        if !status.is_success() {
            let detail = describe_api_error(status, &body);
            crate::desk_log_warn!(
                "luatools_fixes",
                "Signed URL request failed for fix_id='{}' slot='{}': HTTP {} ({})",
                fix_id,
                slot,
                status,
                detail
            );
            return Err(format!(
                "LuaTools fix download returned HTTP {status}: {detail}"
            ));
        }

        let signed: LuaToolsDownloadUrlResponse = serde_json::from_str(&body)
            .map_err(|e| format!("Could not parse LuaTools fix download URL: {e}"))?;
        let download_url = signed.url.trim();
        if download_url.is_empty() {
            return Err("LuaTools returned an empty download link.".to_string());
        }

        crate::desk_log_debug!(
            "luatools_fixes",
            "Fetching payload from signed URL for fix_id='{}' slot='{}'",
            fix_id,
            slot
        );
        let file_response = self
            .client
            .get(download_url)
            .timeout(Duration::from_secs(DOWNLOAD_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("Failed to download LuaTools fix payload: {e}"))?;
        let file_status = file_response.status();
        if !file_status.is_success() {
            crate::desk_log_warn!(
                "luatools_fixes",
                "Signed payload download failed for fix_id='{}' slot='{}': HTTP {}",
                fix_id,
                slot,
                file_status
            );
            return Err(format!(
                "LuaTools fix payload download returned HTTP {file_status}"
            ));
        }
        let bytes = file_response
            .bytes()
            .await
            .map_err(|e| format!("Could not read LuaTools fix payload: {e}"))?;
        crate::desk_log_info!(
            "luatools_fixes",
            "Downloaded LuaTools fix_id='{}' slot='{}' ({} bytes)",
            fix_id,
            slot,
            bytes.len()
        );
        Ok(bytes.to_vec())
    }

    /// Fetches today's UTC download count (`user_downloads` via PostgREST
    /// `HEAD` with `Prefer: count=exact`) and supporter status in parallel.
    pub async fn fetch_usage(&self) -> Result<LuaToolsUsage, String> {
        let Ok(access_token) = self.auth.valid_access_token().await else {
            return Ok(LuaToolsUsage::signed_out());
        };
        let (usage_res, supporter_res) = tokio::join!(
            self.fetch_daily_download_count(&access_token),
            self.fetch_supporter_status(&access_token),
        );
        let usage = usage_res?;
        let is_supporter = supporter_res.unwrap_or(false);
        Ok(LuaToolsUsage {
            signed_in: true,
            usage,
            limit: DAILY_DOWNLOAD_LIMIT,
            is_supporter,
        })
    }

    async fn fetch_daily_download_count(&self, access_token: &str) -> Result<u32, String> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let today_utc = today_utc_iso_start(now_secs);
        let response = self
            .client
            .head(format!("{SUPABASE_URL}/rest/v1/user_downloads"))
            .header("apikey", SUPABASE_ANON_KEY)
            .header("Prefer", "count=exact")
            .bearer_auth(access_token)
            .query(&[
                ("select", "appid".to_string()),
                ("downloaded_at", format!("gte.{today_utc}")),
            ])
            .timeout(Duration::from_secs(USAGE_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("Could not query LuaTools daily quota: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "LuaTools daily quota check returned HTTP {}",
                response.status()
            ));
        }
        let range = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        Ok(parse_content_range_total(range).unwrap_or(0))
    }

    async fn fetch_supporter_status(&self, access_token: &str) -> Result<bool, String> {
        let response = self
            .client
            .get(format!("{API_BASE_URL}/api/me/supporter-status"))
            .bearer_auth(access_token)
            .timeout(Duration::from_secs(USAGE_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("Could not check LuaTools supporter status: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "LuaTools supporter check returned HTTP {}",
                response.status()
            ));
        }
        let body: SupporterStatusResponse = response
            .json()
            .await
            .map_err(|e| format!("Could not parse LuaTools supporter status: {e}"))?;
        Ok(body.is_supporter)
    }

    /// Queries the direct LuaTools manifest backend (`GET /check_apis?appid=…`)
    /// first — the same endpoint the official client uses — and falls back to
    /// the authenticated `https://lua.tools/api/manifest/check` proxy if the
    /// direct check fails.
    async fn source_statuses(
        &self,
        app_id: u32,
        access_token: &str,
    ) -> Result<HashMap<String, String>, String> {
        match self.direct_source_statuses(app_id).await {
            Ok(statuses) if !statuses.is_empty() => Ok(statuses),
            Ok(_) => {
                crate::desk_log_debug!(
                    "luatools",
                    "Direct check_apis returned empty map for {}; trying lua.tools proxy",
                    crate::core::logger::format_appid(app_id)
                );
                self.proxy_source_statuses(app_id, access_token).await
            }
            Err(direct_error) => {
                crate::desk_log_warn!(
                    "luatools",
                    "Direct check_apis failed for {}: {}; trying lua.tools proxy",
                    crate::core::logger::format_appid(app_id),
                    direct_error
                );
                self.proxy_source_statuses(app_id, access_token).await
            }
        }
    }

    async fn direct_source_statuses(&self, app_id: u32) -> Result<HashMap<String, String>, String> {
        let response = self
            .client
            .get(DIRECT_CHECK_APIS_URL)
            .header(reqwest::header::USER_AGENT, DIRECT_CHECK_USER_AGENT)
            .query(&[("appid", app_id)])
            .timeout(Duration::from_secs(SOURCE_CHECK_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("Could not reach LuaTools check_apis: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "LuaTools check_apis returned HTTP {}",
                response.status()
            ));
        }
        response
            .json()
            .await
            .map_err(|e| format!("Could not parse LuaTools check_apis response: {e}"))
    }

    async fn proxy_source_statuses(
        &self,
        app_id: u32,
        access_token: &str,
    ) -> Result<HashMap<String, String>, String> {
        let response = self
            .client
            .get(format!("{API_BASE_URL}/api/manifest/check"))
            .bearer_auth(access_token)
            .query(&[("appid", app_id)])
            .timeout(Duration::from_secs(SOURCE_CHECK_TIMEOUT_SECONDS))
            .send()
            .await
            .map_err(|e| format!("Could not check LuaTools sources: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "LuaTools source check returned HTTP {}",
                response.status()
            ));
        }
        response
            .json()
            .await
            .map_err(|e| format!("Could not parse LuaTools source availability: {e}"))
    }
}

/// Turns a lua.tools error body (`{"error": "..."}` or plain text) into the
/// short human-readable detail the UI shows. The 401/429 wording mirrors the
/// official client so users recognise the situation.
pub(crate) fn describe_api_error(status: reqwest::StatusCode, body: &str) -> String {
    let server_message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|e| e.as_str())
                .map(str::to_string)
        })
        .filter(|message| !message.trim().is_empty());
    match status.as_u16() {
        401 => "login required — sign in to LuaTools again from Settings".to_string(),
        429 => server_message
            .unwrap_or_else(|| "rate limit or daily download limit reached (25/day)".to_string()),
        _ => server_message.unwrap_or_else(|| {
            body.chars()
                .take(160)
                .map(|character| {
                    if character.is_control() {
                        ' '
                    } else {
                        character
                    }
                })
                .collect::<String>()
                .trim()
                .to_string()
        }),
    }
}

/// Every `available` source, best first. A stable preference keeps automatic
/// selection deterministic even though JSON object order is not part of the
/// manifest backend contract.
///
/// The order is "ships its own manifests" first: Ryuu / Sushi / Skyflare /
/// TwentyTwo Cloud answer with `<appid>.zip` (Lua + `.manifest` files), so the
/// package is complete on arrival. Luie — lua.tools' own Discord-bot source —
/// answers with a bare Lua, which is only as good as what the per-depot
/// completion can fetch afterwards; Steam no longer hands out manifests for
/// apps the account does not own, so a package that already contains them is
/// the more reliable install. Unknown names follow the known ones,
/// alphabetically.
pub(crate) fn rank_available_sources(statuses: &HashMap<String, String>) -> Vec<String> {
    const PREFERENCE: &[&str] = &["Ryuu", "Sushi", "Skyflare", "TwentyTwo Cloud", "Luie"];
    let is_available = |status: &String| status.eq_ignore_ascii_case("available");
    let mut ranked: Vec<String> = Vec::new();
    for preferred in PREFERENCE {
        if let Some((name, _)) = statuses
            .iter()
            .find(|(name, status)| name.eq_ignore_ascii_case(preferred) && is_available(status))
        {
            ranked.push(name.clone());
        }
    }
    let mut others: Vec<String> = statuses
        .iter()
        .filter(|(name, status)| {
            is_available(status)
                && !PREFERENCE
                    .iter()
                    .any(|known| name.eq_ignore_ascii_case(known))
        })
        .map(|(name, _)| name.clone())
        .collect();
    others.sort();
    ranked.extend(others);
    ranked
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LuaToolsDlcDepotInfo {
    pub depot_id: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub oslist: Option<String>,
    #[serde(default)]
    pub included: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LuaToolsDlcInfo {
    pub appid: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub depot_count: u32,
    #[serde(default)]
    pub have_count: u32,
    #[serde(default)]
    pub missing_count: u32,
    #[serde(default)]
    pub depots: Vec<LuaToolsDlcDepotInfo>,
    #[serde(default)]
    pub can_generate: bool,
}

pub(crate) fn parse_dlc_info_json(body: &str) -> Result<LuaToolsDlcInfo, String> {
    let mut info: LuaToolsDlcInfo = serde_json::from_str(body)
        .map_err(|e| format!("Failed to parse LuaTools DLC info JSON: {e}"))?;
    info.can_generate = info.have_count > 0 || info.missing_count == 0;
    Ok(info)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LuaToolsFixTag {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LuaToolsFix {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<LuaToolsFixTag>,
    #[serde(default)]
    pub has_manifest: bool,
    #[serde(default)]
    pub has_fix: bool,
    #[serde(default)]
    pub manifest_filename: Option<String>,
    #[serde(default)]
    pub fix_filename: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LuaToolsFixesResponse {
    #[serde(default)]
    pub appid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, alias = "header_image")]
    pub header_image: Option<String>,
    #[serde(default)]
    pub fixes: Vec<LuaToolsFix>,
}

#[derive(Debug, Deserialize)]
struct LuaToolsDownloadUrlResponse {
    #[serde(default)]
    url: String,
}

pub(crate) fn parse_denuvo_fixes_json(body: &str) -> Result<LuaToolsFixesResponse, String> {
    serde_json::from_str(body).map_err(|e| format!("Failed to parse LuaTools fixes JSON: {e}"))
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn parse_dlc_info_sets_can_generate_for_available_and_entitlement_dlcs() {
        let with_keys = r#"{
            "appid": "2001",
            "name": "Expansion",
            "depotCount": 2,
            "haveCount": 1,
            "missingCount": 1,
            "depots": [
                { "depotId": "2002", "language": "english", "oslist": "windows", "included": true },
                { "depotId": "2003", "oslist": "linux", "included": false }
            ]
        }"#;
        let parsed = parse_dlc_info_json(with_keys).expect("valid dlc info");
        assert!(parsed.can_generate);
        assert_eq!(parsed.depots.len(), 2);
        assert!(parsed.depots[0].included);

        let no_keys = r#"{
            "appid": "2001",
            "depotCount": 1,
            "haveCount": 0,
            "missingCount": 1,
            "depots": [{ "depotId": "2002", "included": false }]
        }"#;
        let parsed_missing = parse_dlc_info_json(no_keys).expect("valid dlc info");
        assert!(!parsed_missing.can_generate);

        let entitlement_only = r#"{
            "appid": "2005",
            "depotCount": 0,
            "haveCount": 0,
            "missingCount": 0,
            "depots": []
        }"#;
        let parsed_ent = parse_dlc_info_json(entitlement_only).expect("valid dlc info");
        assert!(parsed_ent.can_generate);
    }

    #[test]
    fn today_utc_iso_start_formats_known_dates_including_leap_day() {
        assert_eq!(today_utc_iso_start(0), "1970-01-01T00:00:00Z");
        // 2024-02-29 12:34:56 UTC
        assert_eq!(today_utc_iso_start(1_709_210_096), "2024-02-29T00:00:00Z");
        // 2026-12-12 14:00:00 UTC
        assert_eq!(today_utc_iso_start(1_797_084_000), "2026-12-12T00:00:00Z");
    }

    #[test]
    fn parse_content_range_total_handles_postgrest_formats() {
        assert_eq!(parse_content_range_total("0-24/25"), Some(25));
        assert_eq!(parse_content_range_total("*/0"), Some(0));
        assert_eq!(parse_content_range_total("0-3/4"), Some(4));
        assert_eq!(parse_content_range_total("*/invalid"), None);
        assert_eq!(parse_content_range_total(""), None);
    }

    #[tokio::test]
    async fn public_manifest_mirror_sends_opensteamtool_user_agent_and_handles_status() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = tokio::spawn(async move {
            let mut seen_uas = Vec::new();
            for status_line in ["HTTP/1.1 404 Not Found", "HTTP/1.1 403 Forbidden"] {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.expect("read");
                let req = String::from_utf8_lossy(&buf[..n]);
                let ua = req
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("user-agent")
                            .then(|| v.trim().to_string())
                    })
                    .unwrap_or_default();
                seen_uas.push(ua);
                let resp =
                    format!("{status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                stream.write_all(resp.as_bytes()).await.expect("write");
            }
            seen_uas
        });

        let base = format!("http://{addr}/m");
        let res_404 = fetch_public_manifest_from(&base, 5586511, 8026030105905033939)
            .await
            .expect("404 should return Ok(None)");
        assert!(res_404.is_none());

        let err_403 = fetch_public_manifest_from(&base, 5586511, 8026030105905033939)
            .await
            .expect_err("403 should return Err");
        assert!(err_403.contains("403"), "unexpected error: {err_403}");

        let seen_uas = server.await.expect("server join");
        assert_eq!(seen_uas, vec!["OpenSteamTool/1.0", "OpenSteamTool/1.0"]);
    }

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
    fn parse_denuvo_fixes_response_parses_all_fields_and_defaults() {
        let raw = r##"{
            "appid": "2358720",
            "name": "Black Myth: Wukong",
            "header_image": "https://cdn.example/header.jpg",
            "fixes": [
                {
                    "id": "fix-1",
                    "title": "Denuvo Bypass v1.2",
                    "description": "Includes manifest and crack files",
                    "tags": [
                        { "id": "t1", "name": "Denuvo", "slug": "denuvo", "color": "#ff5500" }
                    ],
                    "hasManifest": true,
                    "hasFix": true,
                    "manifestFilename": "2358720_manifest.zip",
                    "fixFilename": "2358720_fix.zip",
                    "createdAt": "2026-08-10T12:00:00Z"
                },
                {
                    "id": "fix-2",
                    "title": "Minimal Fix"
                }
            ]
        }"##;

        let parsed = parse_denuvo_fixes_json(raw).expect("valid denuvo fixes payload");
        assert_eq!(parsed.appid, "2358720");
        assert_eq!(parsed.name, "Black Myth: Wukong");
        assert_eq!(
            parsed.header_image.as_deref(),
            Some("https://cdn.example/header.jpg")
        );
        assert_eq!(parsed.fixes.len(), 2);
        assert_eq!(parsed.fixes[0].id, "fix-1");
        assert!(parsed.fixes[0].has_manifest);
        assert!(parsed.fixes[0].has_fix);
        assert_eq!(parsed.fixes[0].tags.len(), 1);
        assert_eq!(parsed.fixes[0].tags[0].color.as_deref(), Some("#ff5500"));
        assert_eq!(
            parsed.fixes[0].fix_filename.as_deref(),
            Some("2358720_fix.zip")
        );
        assert!(!parsed.fixes[1].has_manifest);
        assert!(!parsed.fixes[1].has_fix);
        assert!(parsed.fixes[1].tags.is_empty());
    }

    #[tokio::test]
    async fn fetch_denuvo_fixes_from_handles_200_and_404() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("appid=1001") {
                    let body = r#"{"appid":"1001","name":"Test Game","fixes":[{"id":"f1","title":"Fix 1","hasFix":true,"hasManifest":false}]}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    let body = r#"{"error":"not found"}"#;
                    format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let client = LuaToolsClient::new();
        let base = format!("http://{addr}");

        let found = client
            .fetch_denuvo_fixes_from(&base, 1001)
            .await
            .expect("200 should succeed")
            .expect("200 should yield Some");
        assert_eq!(found.fixes.len(), 1);
        assert_eq!(found.fixes[0].id, "f1");

        let missing = client
            .fetch_denuvo_fixes_from(&base, 9999)
            .await
            .expect("404 should succeed with None");
        assert!(missing.is_none());

        server.abort();
    }

    #[tokio::test]
    async fn download_denuvo_slot_from_fetches_signed_url_without_auth_header() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let r2_saw_auth = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let api_saw_auth = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let r2_flag = Arc::clone(&r2_saw_auth);
        let api_flag = Arc::clone(&api_saw_auth);

        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let has_auth = req.to_ascii_lowercase().contains("authorization:");
                let resp = if req.starts_with("GET /api/denuvo/download") {
                    api_flag.store(has_auth, std::sync::atomic::Ordering::SeqCst);
                    let body = format!(r#"{{"url":"http://{addr}/r2/signed-fix.zip"}}"#);
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if req.starts_with("GET /r2/signed-fix.zip") {
                    r2_flag.store(has_auth, std::sync::atomic::Ordering::SeqCst);
                    let body = b"PK\x03\x04dummy-fix";
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                    continue;
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let client = LuaToolsClient::new();
        let base = format!("http://{addr}");

        let invalid = client
            .download_denuvo_slot_from(&base, "fix-1", "invalid", "tok-123")
            .await;
        assert!(invalid.is_err(), "unknown slot must be rejected");

        let bytes = client
            .download_denuvo_slot_from(&base, "fix-1", "fix", "tok-123")
            .await
            .expect("signed R2 download should succeed");
        assert_eq!(bytes, b"PK\x03\x04dummy-fix");
        assert!(
            api_saw_auth.load(std::sync::atomic::Ordering::SeqCst),
            "API endpoint must receive Bearer auth"
        );
        assert!(
            !r2_saw_auth.load(std::sync::atomic::Ordering::SeqCst),
            "Signed R2 URL must NOT receive Authorization header"
        );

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

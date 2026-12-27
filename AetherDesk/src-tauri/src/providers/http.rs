use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, USER_AGENT};
use serde::Deserialize;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_USER_AGENT: &str = "AetherDesk/1.0";
/// Cloudflare DNS-over-HTTPS IP literal so resolution never depends on the
/// system DNS that may be blocked or sinkholed by an ISP.
const DOH_ENDPOINT: &str = "https://1.1.1.1/dns-query";
const DOH_TIMEOUT_SECS: u64 = 5;
const DOH_MIN_TTL_SECS: u64 = 30;
const DOH_MAX_TTL_SECS: u64 = 300;
const MAX_DOH_CACHE_ENTRIES: usize = 256;
const MAX_CLIENT_REGISTRY_ENTRIES: usize = 32;

#[derive(Debug, Deserialize)]
struct DohResponse {
    #[serde(rename = "Status")]
    status: i32,
    #[serde(rename = "Answer", default)]
    answer: Vec<DohAnswer>,
}

#[derive(Debug, Deserialize)]
struct DohAnswer {
    #[serde(rename = "type")]
    record_type: u16,
    #[serde(rename = "TTL", default)]
    ttl: u64,
    #[serde(default)]
    data: String,
}

#[derive(Clone)]
struct CachedDns {
    ips: Vec<IpAddr>,
    expires_at: Instant,
}

/// Returns `true` for hosts that must stay on system DNS / direct literals
/// (IP literals, loopback, `.local`/`.localhost`, or single-label names).
pub(crate) fn should_bypass_doh(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.parse::<IpAddr>().is_ok() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".local")
        || lower.ends_with(".localhost")
        || !lower.contains('.')
}

/// Parses a Cloudflare `application/dns-json` response, keeping A (`1`) and
/// AAAA (`28`) IP records and clamping the cache TTL to `[30s, 300s]`.
pub(crate) fn parse_doh_json(bytes: &[u8]) -> Option<(Vec<IpAddr>, Duration)> {
    let parsed: DohResponse = serde_json::from_slice(bytes).ok()?;
    if parsed.status != 0 {
        return None;
    }
    let mut ips = Vec::new();
    let mut min_ttl: Option<u64> = None;
    for entry in parsed.answer {
        if entry.record_type != 1 && entry.record_type != 28 {
            continue;
        }
        if let Ok(ip) = entry.data.trim().parse::<IpAddr>() {
            ips.push(ip);
            let ttl = entry.ttl;
            min_ttl = Some(match min_ttl {
                Some(current) => current.min(ttl),
                None => ttl,
            });
        }
    }
    if ips.is_empty() {
        return None;
    }
    let clamped = min_ttl
        .unwrap_or(DOH_MIN_TTL_SECS)
        .clamp(DOH_MIN_TTL_SECS, DOH_MAX_TTL_SECS);
    Some((ips, Duration::from_secs(clamped)))
}

/// System-first DNS resolver that auto-escalates to Cloudflare DoH
/// (`1.1.1.1/dns-query`) when system DNS fails for an external hostname.
/// Once DoH succeeds after a system DNS failure, subsequent lookups prefer DoH
/// for the rest of the session to avoid repeated system-DNS stalls.
struct AutoDohResolver {
    doh_client: reqwest::Client,
    cache: Mutex<HashMap<String, CachedDns>>,
    system_dns_suspect: AtomicBool,
}

/// Upper bound for provider manifest/Lua ZIP bodies so a hostile or corrupted
/// upstream cannot trigger unbounded memory growth.
pub const MAX_PROVIDER_PACKAGE_BYTES: usize = 128 * 1024 * 1024;
const MAX_DOH_RESPONSE_BYTES: usize = 64 * 1024;

/// Streams an HTTP response body into memory while enforcing a hard byte cap.
/// Checks `Content-Length` upfront when present and also bounds the streamed
/// chunks for chunked/unknown-length responses.
pub async fn read_bytes_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    if let Some(declared) = response.content_length() {
        if declared > max_bytes as u64 {
            crate::desk_log_warn!(
                "http",
                "sm=http_cap label={} reason=content_length_exceeded declared={} max={}",
                label,
                declared,
                max_bytes
            );
            return Err(format!(
                "{label} response exceeds size limit ({declared} bytes > {max_bytes} bytes)"
            ));
        }
    }
    let initial_cap = response
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map(|n| n.min(max_bytes).min(1024 * 1024))
        .unwrap_or(0);
    let mut out = Vec::with_capacity(initial_cap);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("failed reading {label} body: {e}"))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            let observed = out.len().saturating_add(chunk.len());
            crate::desk_log_warn!(
                "http",
                "sm=http_cap label={} reason=stream_exceeded observed={} max={}",
                label,
                observed,
                max_bytes
            );
            return Err(format!(
                "{label} response exceeds size limit (>{max_bytes} bytes)"
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

impl AutoDohResolver {
    fn new() -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/dns-json"));
        headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
        // Isolated stock client (no custom dns_resolver) to guarantee zero recursion.
        let doh_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(DOH_TIMEOUT_SECS))
            .default_headers(headers)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            doh_client,
            cache: Mutex::new(HashMap::new()),
            system_dns_suspect: AtomicBool::new(false),
        }
    }

    fn cached_ips(&self, host_lower: &str) -> Option<Vec<IpAddr>> {
        let now = Instant::now();
        let guard = self.cache.lock().ok()?;
        let entry = guard.get(host_lower)?;
        (entry.expires_at > now).then(|| entry.ips.clone())
    }

    fn store_cache(&self, host_lower: String, ips: Vec<IpAddr>, ttl: Duration) {
        let now = Instant::now();
        if let Ok(mut guard) = self.cache.lock() {
            if guard.len() >= MAX_DOH_CACHE_ENTRIES && !guard.contains_key(&host_lower) {
                guard.retain(|_, entry| entry.expires_at > now);
                if guard.len() >= MAX_DOH_CACHE_ENTRIES {
                    if let Some(evict_key) = guard
                        .iter()
                        .min_by_key(|(_, entry)| entry.expires_at)
                        .map(|(k, _)| k.clone())
                    {
                        guard.remove(&evict_key);
                    }
                }
            }
            guard.insert(
                host_lower,
                CachedDns {
                    ips,
                    expires_at: now + ttl,
                },
            );
        }
    }

    async fn resolve_via_doh(&self, host: &str) -> Option<Vec<IpAddr>> {
        let key = host.to_ascii_lowercase();
        if let Some(ips) = self.cached_ips(&key) {
            return Some(ips);
        }
        let response = self
            .doh_client
            .get(DOH_ENDPOINT)
            .query(&[("name", host), ("type", "A")])
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let bytes = read_bytes_capped(response, MAX_DOH_RESPONSE_BYTES, "doh_json")
            .await
            .ok()?;
        let (ips, ttl) = parse_doh_json(&bytes)?;
        self.store_cache(key, ips.clone(), ttl);
        Some(ips)
    }

    async fn resolve_via_system(host: &str) -> Result<Vec<SocketAddr>, std::io::Error> {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, 0)).await?.collect();
        if addrs.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("system DNS returned no addresses for {host}"),
            ));
        }
        Ok(addrs)
    }
}

fn auto_doh_resolver() -> Arc<AutoDohResolver> {
    static RESOLVER: OnceLock<Arc<AutoDohResolver>> = OnceLock::new();
    RESOLVER
        .get_or_init(|| Arc::new(AutoDohResolver::new()))
        .clone()
}

impl Resolve for AutoDohResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let resolver = auto_doh_resolver();
        Box::pin(async move {
            if should_bypass_doh(&host) {
                let addrs = Self::resolve_via_system(&host).await?;
                let iter: Addrs = Box::new(addrs.into_iter());
                return Ok(iter);
            }

            if resolver.system_dns_suspect.load(Ordering::Relaxed) {
                if let Some(ips) = resolver.resolve_via_doh(&host).await {
                    let addrs: Vec<SocketAddr> =
                        ips.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect();
                    let iter: Addrs = Box::new(addrs.into_iter());
                    return Ok(iter);
                }
                let addrs = Self::resolve_via_system(&host).await?;
                let iter: Addrs = Box::new(addrs.into_iter());
                return Ok(iter);
            }

            match Self::resolve_via_system(&host).await {
                Ok(addrs) => {
                    let iter: Addrs = Box::new(addrs.into_iter());
                    Ok(iter)
                }
                Err(system_err) => {
                    if let Some(ips) = resolver.resolve_via_doh(&host).await {
                        resolver.system_dns_suspect.store(true, Ordering::Relaxed);
                        crate::desk_log_info!(
                            "http",
                            "System DNS failed for '{}'; switched session to Cloudflare DoH ({} IP(s))",
                            host,
                            ips.len()
                        );
                        let addrs: Vec<SocketAddr> =
                            ips.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect();
                        let iter: Addrs = Box::new(addrs.into_iter());
                        Ok(iter)
                    } else {
                        Err(Box::new(system_err) as Box<dyn std::error::Error + Send + Sync>)
                    }
                }
            }
        })
    }
}

/// Shared connection pools keyed by `(timeout, headers)`.
///
/// `reqwest::Client` is cheap to clone (the pool is shared), but expensive to
/// build (new pool, new TLS state). Every provider goes through here so a
/// typed store search or a depot fan-out reuses pools instead of rebuilding
/// them per keystroke or per row.
static REGISTRY: OnceLock<Mutex<HashMap<ClientKey, (reqwest::Client, u64)>>> = OnceLock::new();
static REGISTRY_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientKey {
    timeout_secs: u64,
    headers: Vec<(String, Vec<u8>)>,
}

fn fingerprint(headers: &HeaderMap) -> Vec<(String, Vec<u8>)> {
    let mut items: Vec<(String, Vec<u8>)> = headers
        .iter()
        .map(|(name, value)| (name.as_str().to_string(), value.as_bytes().to_vec()))
        .collect();
    items.sort();
    items
}

/// Shared client for a timeout: same pool on every call with the same timeout.
pub fn shared_client(timeout_secs: u64) -> reqwest::Client {
    shared_client_with_headers(timeout_secs, HeaderMap::new())
}

/// Shared client for a timeout plus custom headers (e.g. Authorization).
/// The default User-Agent is applied exactly like `build_client_with_headers`.
pub fn shared_client_with_headers(timeout_secs: u64, extra_headers: HeaderMap) -> reqwest::Client {
    let mut headers = extra_headers;
    headers
        .entry(USER_AGENT)
        .or_insert(HeaderValue::from_static(DEFAULT_USER_AGENT));
    let key = ClientKey {
        timeout_secs,
        headers: fingerprint(&headers),
    };
    if let Ok(guard) = REGISTRY.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        if let Some((client, _)) = guard.get(&key) {
            return client.clone();
        }
    }
    let client = build_client_with_headers(timeout_secs, headers);
    // A poisoned lock only costs one unshared build; never panic here.
    if let Ok(mut guard) = REGISTRY.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        if guard.len() >= MAX_CLIENT_REGISTRY_ENTRIES && !guard.contains_key(&key) {
            if let Some(evict_key) = guard
                .iter()
                .min_by_key(|(_, (_, seq))| *seq)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&evict_key);
            }
        }
        let seq = REGISTRY_SEQ.fetch_add(1, Ordering::Relaxed);
        guard.insert(key, (client.clone(), seq));
    }
    client
}

/// Low-level constructor shared by the registry below: timeout plus
/// default User-Agent, with a fallback to a plain client.
pub fn build_client_with_headers(timeout_secs: u64, extra_headers: HeaderMap) -> reqwest::Client {
    let mut headers = extra_headers;
    headers
        .entry(USER_AGENT)
        .or_insert(HeaderValue::from_static(DEFAULT_USER_AGENT));

    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .default_headers(headers)
        .dns_resolver(auto_doh_resolver())
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_ignores_header_insertion_order() {
        let mut first = HeaderMap::new();
        first.insert("x-api-key", HeaderValue::from_static("secret"));
        first.insert("x-other", HeaderValue::from_static("1"));
        let mut second = HeaderMap::new();
        second.insert("x-other", HeaderValue::from_static("1"));
        second.insert("x-api-key", HeaderValue::from_static("secret"));
        assert_eq!(fingerprint(&first), fingerprint(&second));
    }

    #[test]
    fn fingerprint_separates_timeouts_values_and_names() {
        let base = HeaderMap::new();
        let key = |timeout: u64, headers: &HeaderMap| ClientKey {
            timeout_secs: timeout,
            headers: fingerprint(headers),
        };
        assert_ne!(key(5, &base), key(10, &base));
        let mut other = HeaderMap::new();
        other.insert("x-api-key", HeaderValue::from_static("different"));
        let mut named = HeaderMap::new();
        named.insert("x-api-key", HeaderValue::from_static("secret"));
        assert_ne!(fingerprint(&other), fingerprint(&named));
        assert_ne!(key(5, &other), key(5, &named));
    }

    #[test]
    fn shared_clients_build_and_reuse_without_panic() {
        let first = shared_client(7);
        let second = shared_client(7);
        let _ = (first, second);
        let keyed = shared_client_with_headers(7, HeaderMap::new());
        let _ = keyed;
    }

    #[test]
    fn doh_bypass_skips_local_and_ip_literals() {
        assert!(should_bypass_doh(""));
        assert!(should_bypass_doh("127.0.0.1"));
        assert!(should_bypass_doh("1.1.1.1"));
        assert!(should_bypass_doh("localhost"));
        assert!(should_bypass_doh("printer.local"));
        assert!(should_bypass_doh("dev.localhost"));
        assert!(should_bypass_doh("intranet"));
        assert!(!should_bypass_doh("lua.tools"));
        assert!(!should_bypass_doh("store.steampowered.com"));
    }

    #[test]
    fn parse_doh_json_extracts_a_and_aaaa_and_clamps_ttl() {
        let body = br#"{
            "Status": 0,
            "Answer": [
                {"type": 5, "TTL": 10, "data": "alias.example.com."},
                {"type": 1, "TTL": 5, "data": "104.21.1.2"},
                {"type": 28, "TTL": 900, "data": "2606:4700::1"}
            ]
        }"#;
        let (ips, ttl) = parse_doh_json(body).expect("valid DoH payload");
        assert_eq!(ips.len(), 2);
        assert_eq!(ttl, Duration::from_secs(DOH_MIN_TTL_SECS));

        let high_ttl = br#"{"Status":0,"Answer":[{"type":1,"TTL":3600,"data":"1.2.3.4"}]}"#;
        let (_, ttl) = parse_doh_json(high_ttl).expect("high ttl payload");
        assert_eq!(ttl, Duration::from_secs(DOH_MAX_TTL_SECS));

        let nxdomain = br#"{"Status":3,"Answer":[]}"#;
        assert!(parse_doh_json(nxdomain).is_none());
    }

    #[tokio::test]
    async fn read_bytes_capped_rejects_oversized_content_length_and_stream() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 1024];
                let n = sock.read(&mut req).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req[..n]);
                if req_str.contains("/declared") {
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9999\r\n\r\n")
                        .await;
                } else {
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n0123456789abcdef\r\n0\r\n\r\n",
                        )
                        .await;
                }
            }
        });

        let client = reqwest::Client::new();
        let resp1 = client
            .get(format!("http://{addr}/declared"))
            .send()
            .await
            .unwrap();
        let err1 = read_bytes_capped(resp1, 8, "test_declared")
            .await
            .unwrap_err();
        assert!(err1.contains("exceeds size limit"));

        let resp2 = client
            .get(format!("http://{addr}/chunked"))
            .send()
            .await
            .unwrap();
        let err2 = read_bytes_capped(resp2, 8, "test_chunked")
            .await
            .unwrap_err();
        assert!(err2.contains("exceeds size limit"));

        server.await.unwrap();
    }

    #[test]
    fn doh_cache_enforces_capacity_and_evicts_expired_or_oldest() {
        let resolver = AutoDohResolver::new();
        let ip: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap()];
        let past = Instant::now().checked_sub(Duration::from_secs(10)).unwrap();

        resolver.cache.lock().unwrap().insert(
            "expired.example".to_string(),
            CachedDns {
                ips: ip.clone(),
                expires_at: past,
            },
        );
        for i in 0..(MAX_DOH_CACHE_ENTRIES - 1) {
            resolver.store_cache(
                format!("host-{i}.example"),
                ip.clone(),
                Duration::from_secs(60 + i as u64),
            );
        }
        assert_eq!(resolver.cache.lock().unwrap().len(), MAX_DOH_CACHE_ENTRIES);

        // Next insert purges the expired entry first without dropping live hosts.
        resolver.store_cache(
            "fresh.example".to_string(),
            ip.clone(),
            Duration::from_secs(600),
        );
        {
            let guard = resolver.cache.lock().unwrap();
            assert_eq!(guard.len(), MAX_DOH_CACHE_ENTRIES);
            assert!(!guard.contains_key("expired.example"));
            assert!(guard.contains_key("host-0.example"));
            assert!(guard.contains_key("fresh.example"));
        }

        // With all entries live, inserting one more evicts the earliest-expiring entry (`host-0`).
        resolver.store_cache("overflow.example".to_string(), ip, Duration::from_secs(600));
        let guard = resolver.cache.lock().unwrap();
        assert_eq!(guard.len(), MAX_DOH_CACHE_ENTRIES);
        assert!(!guard.contains_key("host-0.example"));
        assert!(guard.contains_key("overflow.example"));
    }

    #[test]
    fn client_registry_enforces_capacity() {
        for i in 0..(MAX_CLIENT_REGISTRY_ENTRIES + 8) {
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-test-slot",
                HeaderValue::from_str(&format!("{i}")).unwrap(),
            );
            let _ = shared_client_with_headers(15 + i as u64, headers);
        }
        let len = REGISTRY.get().unwrap().lock().unwrap().len();
        assert!(
            len <= MAX_CLIENT_REGISTRY_ENTRIES,
            "client registry exceeded cap: {len} > {MAX_CLIENT_REGISTRY_ENTRIES}"
        );
    }
}

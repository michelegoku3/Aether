use crate::manifest::package::{ManifestPackage, ManifestPackageExtractor};
use crate::providers::http;
use reqwest::header::{HeaderMap, HeaderValue};

const BASE_URL: &str = "https://generator.ryuu.lol";
const RYUU_TIMEOUT_SECONDS: u64 = 15;

/// Client for `generator.ryuu.lol` — same shape as Hubcap
/// but with `X-Auth-Key` header and a single download endpoint.
///
/// All Hubcap `has_manifest` / `search` logic stays Hubcap-only;
/// Ryuu is *download-only* (no library/search, no available-badge).
/// Daily limit is 50 (enforced server-side, no stats endpoint).
#[derive(Clone)]
pub struct RyuuClient {
    api_key: String,
    client: reqwest::Client,
}

impl RyuuClient {
    pub fn new(api_key: String) -> Self {
        let mut headers = HeaderMap::new();
        // Ryuu accepts `X-Auth-Key` header (also `auth_key` query, but header is cleaner).
        if let Ok(v) = HeaderValue::from_str(&api_key) {
            headers.insert("X-Auth-Key", v);
        }
        Self {
            api_key,
            client: http::shared_client_with_headers(RYUU_TIMEOUT_SECONDS, headers),
        }
    }

    fn headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(&self.api_key) {
            h.insert("X-Auth-Key", v);
        }
        h
    }

    /// Downloads Ryuu's ZIP for `app_id` and extracts it as `ManifestPackage`.
    /// Uses `GET /api/download/{appid}` (no `file_type` → ZIP). The ZIP
    /// layout is the same as Hubcap's: a Lua file + optional `.manifest` files,
    /// so we can reuse `ManifestPackageExtractor`.
    pub async fn download_lua_package(&self, app_id: u32) -> Result<ManifestPackage, String> {
        let bytes = self.download_zip(app_id).await?;
        ManifestPackageExtractor::from_zip(app_id, bytes.as_ref())
    }

    async fn download_zip(&self, app_id: u32) -> Result<Vec<u8>, String> {
        crate::desk_log_info!(
            "ryuu",
            "Requesting Ryuu manifest ZIP for {} from {}",
            crate::core::logger::format_appid(app_id),
            BASE_URL
        );
        let url = format!("{}/api/download/{}", BASE_URL, app_id);
        // Ryuu also supports `?auth_key=` as a query fallback, but the header is
        // enough. Keep the request minimal: just the path, auth via header.
        let resp = self
            .client
            .get(&url)
            .headers(self.headers())
            .send()
            .await
            .map_err(|e| {
                crate::desk_log_error!(
                    "ryuu",
                    "Network error requesting Ryuu manifest ZIP for {}: {}",
                    crate::core::logger::format_appid(app_id),
                    e
                );
                format!("Ryuu network error: {}", e)
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            crate::desk_log_error!(
                "ryuu",
                "Ryuu manifest ZIP request for {} failed with HTTP status {}",
                crate::core::logger::format_appid(app_id),
                status
            );
            return Err(format_http_error(app_id, status));
        }

        let bytes =
            http::read_bytes_capped(resp, http::MAX_PROVIDER_PACKAGE_BYTES, "ryuu_manifest_zip")
                .await
                .map_err(|e| {
                    crate::desk_log_error!(
                        "ryuu",
                        "Failed to read Ryuu manifest ZIP bytes for {}: {}",
                        crate::core::logger::format_appid(app_id),
                        e
                    );
                    format!("Failed to read Ryuu ZIP: {}", e)
                })?;
        crate::desk_log_info!(
            "ryuu",
            "Downloaded Ryuu manifest ZIP for {} successfully ({} bytes)",
            crate::core::logger::format_appid(app_id),
            bytes.len()
        );
        Ok(bytes)
    }
}

fn format_http_error(app_id: u32, status: reqwest::StatusCode) -> String {
    if status == reqwest::StatusCode::NOT_FOUND {
        return format!("Ryuu does not have this game (App ID {app_id})");
    }
    format!("Ryuu returned HTTP {} for App ID {}", status, app_id)
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn not_found_reports_ryuu_does_not_have_game() {
        let msg = format_http_error(5586510, reqwest::StatusCode::NOT_FOUND);
        assert_eq!(msg, "Ryuu does not have this game (App ID 5586510)");
    }

    #[test]
    fn server_error_preserves_http_status() {
        let msg = format_http_error(5586510, reqwest::StatusCode::BAD_GATEWAY);
        assert!(msg.contains("502"), "unexpected error: {msg}");
    }
}

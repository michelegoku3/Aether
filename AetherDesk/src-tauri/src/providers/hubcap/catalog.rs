use std::collections::HashSet;

use super::client::HubcapClient;
use super::types::{
    HubcapGameItem, HubcapLibraryResponse, HubcapSearchResponse, BASE_URL, CATALOG_SEARCH_LIMIT,
    LIBRARY_SEARCH_LIMIT,
};

impl HubcapClient {
    /// Broad recall search: `GET /library?search=…` with a large page size.
    pub async fn search_library(&self, query: &str) -> Result<Vec<HubcapGameItem>, String> {
        let url = format!("{}/library", BASE_URL);
        let params: Vec<(&str, String)> = vec![
            ("search", query.to_string()),
            ("limit", LIBRARY_SEARCH_LIMIT.to_string()),
        ];
        let response = self
            .send(self.client.get(&url).headers(self.headers()).query(&params))
            .await
            .map_err(|e| format!("Hubcap API network error: {}", e))?;

        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if Self::is_soft_failure(status) {
            crate::desk_log_warn!(
                "hubcap",
                "Library search soft-failed HTTP {} query_len={}",
                status,
                query.len()
            );
            return Err(format!("Hubcap /library returned HTTP {}", status.as_u16()));
        }

        if !status.is_success() {
            return Err(format!("Hubcap /library returned HTTP {}", status.as_u16()));
        }

        let data = response
            .json::<HubcapLibraryResponse>()
            .await
            .map_err(|e| format!("Failed to parse Hubcap /library response: {}", e))?;

        Ok(data.games)
    }

    /// Precise search: `GET /search?q=…`.
    pub async fn search_games(&self, query: &str) -> Result<Vec<HubcapGameItem>, String> {
        let url = format!("{}/search", BASE_URL);
        let mut params: Vec<(&str, String)> = vec![
            ("q", query.to_string()),
            ("limit", CATALOG_SEARCH_LIMIT.to_string()),
        ];
        if query.trim().parse::<u32>().is_ok() {
            params.push(("appid", "true".to_string()));
        }

        let response = self
            .send(self.client.get(&url).headers(self.headers()).query(&params))
            .await
            .map_err(|e| format!("Hubcap API network error: {}", e))?;

        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if Self::is_soft_failure(status) {
            crate::desk_log_warn!(
                "hubcap",
                "Catalog search soft-failed HTTP {} query_len={}",
                status,
                query.len()
            );
            return Err(format!("Hubcap /search returned HTTP {}", status.as_u16()));
        }

        if !status.is_success() {
            return Err(format!("Hubcap /search returned HTTP {}", status.as_u16()));
        }

        let data = response
            .json::<HubcapSearchResponse>()
            .await
            .map_err(|e| format!("Failed to parse Hubcap /search response: {}", e))?;

        Ok(data.into_items())
    }

    /// One logical search against Hubcap, backed by two requests with different
    /// endpoints issued in parallel (`/library` + `/search`).
    ///
    /// The flag reports whether at least one endpoint answered. An empty `Ok`
    /// still counts as answered: the host replied, it just had no matches. That
    /// is what lets callers tell "no results" from "nobody answered" without a
    /// separate connectivity probe.
    pub async fn search_all_reported(&self, query: &str) -> (Vec<HubcapGameItem>, bool) {
        let (library_result, games_result) =
            tokio::join!(self.search_library(query), self.search_games(query),);

        let mut merged: Vec<HubcapGameItem> = Vec::new();
        let mut seen_ids: HashSet<u32> = HashSet::new();
        let mut answered = false;

        for result in [library_result, games_result] {
            match result {
                Ok(items) => {
                    answered = true;
                    for item in items {
                        if item.app_id != 0 && seen_ids.insert(item.app_id) {
                            merged.push(item);
                        }
                    }
                }
                Err(error) => {
                    crate::desk_log_warn!(
                        "hubcap",
                        "Search endpoint failed query_len={}: {}",
                        query.len(),
                        error
                    );
                }
            }
        }

        (merged, answered)
    }
}

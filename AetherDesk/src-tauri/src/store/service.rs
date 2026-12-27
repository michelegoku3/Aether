use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Overall wall-clock budget for the whole Hubcap availability lookup
/// (2 endpoints × up to 2 query variants). The two endpoint calls inside
/// each variant run in parallel, so this is not a per-request timeout:
/// it only guards against the minority of runs where Hubcap hangs.
const HUBCAP_SEARCH_BUDGET_MS: u64 = 6000;

/// Hard cap on rows sent to the GetItems metadata batch. The UI paginates 20
/// cards at a time, so 80 classified rows (4 pages) is generous, and it keeps
/// the batch at one chunk (~48 ids) in the common case instead of several
/// sequential ones for franchise-wide queries.
const MAX_CLASSIFIED_RESULTS: usize = 80;

/// Per-probe timeout of the Hubcap exact-match `has_manifest` fallback. The
/// probes run in parallel with each other and with the GetItems batch, so
/// this only bounds how long a hanging Hubcap can hold a search back.
const EXACT_PROBE_TIMEOUT_MS: u64 = 2500;
use super::mapping::{
    categories_from_store_meta, metascore_from_store_item, platforms_from_store_item,
    platforms_from_store_meta, price_from_store_item, price_from_store_meta,
};
pub use super::model::UnifiedStoreGame;
use crate::providers::health::{self, StoreSource};
use crate::providers::hubcap::HubcapClient;
use crate::steam::store::SteamStore;
use crate::steam::store_items;
use crate::store::{aliases, normalize};

pub struct StoreService {
    steam_store: SteamStore,
}

impl StoreService {
    pub fn new() -> Self {
        Self {
            steam_store: SteamStore::new(),
        }
    }

    /// Scored match of `query` against `name` on normalized text: exact (0),
    /// prefix (<100), substring (<1000), no match (10000).
    pub fn calculate_relevance_score(&self, query: &str, name: &str) -> usize {
        normalize::relevance_score(query, name)
    }

    /// Collect the merged Hubcap availability set for a query.
    ///
    /// Query variants:
    ///   1. `aliases::primary_variants` (original + first alias expansion).
    ///   2. For each variant, a *sanitized* form where punctuation/symbols are
    ///      replaced by spaces (e.g. "Take Me To The Dungeon!!" → "Take Me To The Dungeon").
    ///      Hubcap's substring matcher treats `!` literally and can 400-soft-fail;
    ///      the sanitized variant guarantees a punctuation-insensitive second shot
    ///      without requiring server-side changes.
    ///
    /// Deduplicated case-insensitively, capped to 4 parallel `search_all` calls
    /// (each itself fans out to `/library` + `/search`). Bounded by
    /// `HUBCAP_SEARCH_BUDGET_MS`; any failure degrades to empty so Steam still renders.
    /// The boolean reports whether at least one endpoint answered, so callers
    /// can distinguish "no matches" from "nobody answered".
    async fn collect_hubcap_hits(
        &self,
        query: &str,
        hubcap_client: Option<&HubcapClient>,
    ) -> (Vec<crate::providers::hubcap::HubcapGameItem>, bool) {
        let Some(client) = hubcap_client else {
            return (Vec::new(), false);
        };

        // Build deduplicated Hubcap query set: alias expansions + sanitized punctuation.
        let base_variants = aliases::primary_variants(query);
        let mut all_queries: Vec<String> = Vec::new();
        let mut seen_lower: HashSet<String> = HashSet::new();
        for base in &base_variants {
            let mut candidates: Vec<String> = vec![base.clone()];
            if let Some(san) = normalize::sanitize_query_for_hubcap(base) {
                candidates.push(san);
            }
            candidates.extend(normalize::split_mixed_script_queries(base));
            for candidate in candidates {
                if candidate.is_empty() {
                    continue;
                }
                let lower = candidate.to_lowercase();
                if seen_lower.insert(lower) {
                    all_queries.push(candidate);
                }
            }
        }
        // Hard cap to 4 to bound network fan-out (2 alias * 2 sanitized).
        if all_queries.len() > 4 {
            all_queries.truncate(4);
        }

        if all_queries.is_empty() {
            return (Vec::new(), false);
        }

        let client_for_lookup = client.clone();
        let queries_for_lookup = all_queries.clone();
        let lookup = async move {
            let mut set = tokio::task::JoinSet::new();
            for (idx, q) in queries_for_lookup.into_iter().enumerate() {
                let c = client_for_lookup.clone();
                set.spawn(async move { (idx, c.search_all_reported(&q).await) });
            }
            let mut ordered: Vec<Option<(Vec<crate::providers::hubcap::HubcapGameItem>, bool)>> =
                vec![None; set.len()];
            while let Some(res) = set.join_next().await {
                if let Ok((idx, batch)) = res {
                    ordered[idx] = Some(batch);
                }
            }

            let mut merged: Vec<crate::providers::hubcap::HubcapGameItem> = Vec::new();
            let mut seen_ids = HashSet::new();
            let mut answered = false;
            for (batch, batch_answered) in ordered.into_iter().flatten() {
                answered |= batch_answered;
                for item in batch {
                    if seen_ids.insert(item.app_id) {
                        merged.push(item);
                    }
                }
            }
            (merged, answered)
        };

        match tokio::time::timeout(Duration::from_millis(HUBCAP_SEARCH_BUDGET_MS), lookup).await {
            Ok((games, answered)) => {
                crate::desk_log_info!(
                    "store",
                    "Hubcap search for '{}' ({} variant(s), {} queries) returned {} games",
                    query,
                    base_variants.len(),
                    all_queries.len(),
                    games.len()
                );
                (games, answered)
            }
            Err(_) => {
                crate::desk_log_warn!(
                    "store",
                    "Hubcap search timeout for '{}' ({}ms)",
                    query,
                    HUBCAP_SEARCH_BUDGET_MS
                );
                // A timed-out search produced no usable answer, so this counts
                // as "nobody answered" for the diagnosis.
                (Vec::new(), false)
            }
        }
    }

    /// Store front page: **Steam-only by design**.
    ///
    /// The store front must never touch Hubcap: per-item `/status` checks
    /// fanned out to 20–40 requests in a few seconds during normal browsing
    /// (2 pages preloaded on startup), which tripped Hubcap's per-IP rate
    /// limit almost immediately. Rows therefore carry no availability badge;
    /// the search flow remains the single place where Hubcap contributes the
    /// `has_manifest` flag.
    pub async fn trending_store(
        &self,
        store_front_filter: &str,
        start: usize,
        count: usize,
        show_store_dlcs: bool,
        show_store_nsfw: bool,
        show_store_delisted: bool,
        steam_country_code: &str,
    ) -> Result<Vec<UnifiedStoreGame>, String> {
        let steam_items = self
            .steam_store
            .store_front_for_country(store_front_filter, start, count, steam_country_code)
            .await?;

        if steam_items.is_empty() {
            return Ok(Vec::new());
        }

        let mut seen_ids = HashSet::new();
        let mut unified_list: Vec<UnifiedStoreGame> = Vec::new();
        for item in steam_items {
            if !seen_ids.insert(item.id) {
                continue;
            }
            unified_list.push(UnifiedStoreGame {
                id: item.id,
                name: item.name.clone(),
                app_id: item.id.to_string(),
                // Steam-only store front: availability is unknown here by design
                // (see the method doc — Hubcap status fan-out caused rate limits).
                has_manifest: false,
                has_denuvo: false,
                has_nsfw: false,
                has_delisted: false,
                image_url: item.image_url.clone(),
                hero_image_url: String::new(),
                store_kind: item.item_type.clone().unwrap_or_default(),
                release_date_unix: None,
                original_release_date_unix: None,
                store_url_path: None,
                price: price_from_store_item(&item),
                metascore: metascore_from_store_item(&item),
                controller_support: item.controller_support.clone(),
                platforms: platforms_from_store_item(&item),
                store_categories: None,
                content_descriptor_ids: Vec::new(),
            });
        }

        let meta_map = if !unified_list.is_empty() {
            let ids: Vec<u32> = unified_list.iter().map(|game| game.id).collect();
            store_items::fetch_store_items_for_country(ids, steam_country_code).await
        } else {
            HashMap::new()
        };

        for game in unified_list.iter_mut() {
            let meta = meta_map.get(&game.id).cloned().unwrap_or_default();
            game.has_nsfw = store_items::is_nsfw(&meta, &game.name);
            game.has_delisted = meta.is_delisted;
            if !meta.kind.is_empty() {
                game.store_kind = meta.kind.clone();
            }
            game.release_date_unix = meta.release_date_unix.or(game.release_date_unix);
            game.original_release_date_unix = meta
                .original_release_date_unix
                .or(game.original_release_date_unix);
            game.store_url_path = meta
                .store_url_path
                .clone()
                .or_else(|| game.store_url_path.clone());
            if let Some(url) = meta
                .library_capsule_url
                .as_ref()
                .filter(|url| !url.trim().is_empty())
            {
                game.image_url = url.clone();
            }
            if let Some(url) = meta
                .hero_image_url
                .as_ref()
                .filter(|url| !url.trim().is_empty())
            {
                game.hero_image_url = url.clone();
            }
            game.platforms = Some(platforms_from_store_meta(&meta));
            game.store_categories = Some(categories_from_store_meta(&meta));
            game.content_descriptor_ids = meta.content_descriptor_ids.clone();
            if game.price.is_none() {
                game.price = price_from_store_meta(&meta);
            }
        }

        unified_list.retain(|game| {
            let meta = meta_map.get(&game.id).cloned().unwrap_or_default();
            if is_hardware_app(game.id, &meta.kind) {
                return false;
            }
            if !show_store_dlcs && store_items::is_dlc_like(&meta) {
                return false;
            }
            if !show_store_nsfw && store_items::is_nsfw(&meta, &game.name) {
                return false;
            }
            if !show_store_delisted && meta.is_delisted {
                return false;
            }
            true
        });

        Ok(unified_list)
    }

    /// Queries Steam and Hubcap in parallel, merges, and applies high-fidelity fuzzy/relevance sorting.
    ///
    /// Source roles (mirroring the simple part of SFF's store search):
    ///   * Steam `storesearch` is the *catalog*: names and cover images.
    ///   * Hubcap is the *availability authority*: for every query variant
    ///     (original + first alias expansion) both `/library` and `/search`
    ///     are queried in parallel and merged by app id.
    ///     Neither source may take the other down: a Steam outage still yields the
    ///     Hubcap-only list, a Hubcap outage still yields the plain Steam catalog.
    pub async fn search_store(
        &self,
        query: &str,
        hubcap_client: Option<HubcapClient>,
        show_store_dlcs: bool,
        show_store_nsfw: bool,
        show_store_delisted: bool,
        steam_country_code: &str,
    ) -> Result<Vec<UnifiedStoreGame>, String> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }

        // 1. Fetch from Steam and Hubcap in parallel.
        // Steam: try both raw and sanitized query (punctuation-insensitive) in parallel,
        // mirroring Hubcap's sanitized fallback. Storesearch handles `!!` today, but
        // sanitization guarantees coverage if Steam's matcher ever treats symbols literally
        // or if Hubcap's name copy differs in punctuation.
        let steam_queries: Vec<String> = {
            let mut v: Vec<String> = Vec::new();
            let mut seen = HashSet::new();
            let push = |list: &mut Vec<String>, seen: &mut HashSet<String>, value: String| {
                let key = value.trim().to_lowercase();
                if key.is_empty() || !seen.insert(key) {
                    return;
                }
                list.push(value);
            };
            for variant in aliases::primary_variants(query) {
                push(&mut v, &mut seen, variant.clone());
                if let Some(san) = normalize::sanitize_query_for_hubcap(&variant) {
                    push(&mut v, &mut seen, san);
                }
                for script_part in normalize::split_mixed_script_queries(&variant) {
                    push(&mut v, &mut seen, script_part);
                }
            }
            let max_variants = if normalize::split_mixed_script_queries(query).is_empty() {
                3
            } else {
                4
            };
            if v.len() > max_variants {
                v.truncate(max_variants);
            }
            v
        };
        let steam_store_clone = self.steam_store.clone();
        let steam_queries_for_fut = steam_queries.clone();
        let steam_future = async move {
            let mut merged: Vec<crate::steam::store::SteamStoreItem> = Vec::new();
            let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
            let mut answered = false;
            let mut first_error: Option<String> = None;
            let mut set = tokio::task::JoinSet::new();
            for (idx, q) in steam_queries_for_fut.into_iter().enumerate() {
                let s = steam_store_clone.clone();
                let country = steam_country_code.to_string();
                set.spawn(async move { (idx, s.search_catalog_for_country(&q, &country).await) });
            }
            let mut ordered: Vec<Option<Result<Vec<crate::steam::store::SteamStoreItem>, String>>> =
                vec![None; set.len()];
            while let Some(res) = set.join_next().await {
                if let Ok((idx, batch)) = res {
                    ordered[idx] = Some(batch);
                }
            }
            for res in ordered.into_iter().flatten() {
                match res {
                    Ok(items) => {
                        // Any Ok, even an empty one, proves Steam answered; an
                        // empty merged list then means "no matches".
                        answered = true;
                        for it in items {
                            if seen.insert(it.id) {
                                merged.push(it);
                            }
                        }
                    }
                    Err(e) => {
                        crate::desk_log_warn!(
                            "store",
                            "Steam catalog chunk failed for '{}': {}",
                            query,
                            e
                        );
                        if first_error.is_none() {
                            first_error = Some(e);
                        }
                    }
                }
            }
            if answered {
                Ok(merged)
            } else if let Some(error) = first_error {
                Err(error)
            } else {
                // No variant was attempted, so nothing failed: this is an empty
                // answer, not a transport error.
                Ok(merged)
            }
        };

        let hubcap_future = self.collect_hubcap_hits(query, hubcap_client.as_ref());

        let (steam_res, (hubcap_res, hubcap_answered)) = tokio::join!(steam_future, hubcap_future);
        let steam_answered = steam_res.is_ok();
        // Record what the parallel requests already observed; no extra probe.
        // Hubcap is only recorded when it took part: a search without an API
        // key says nothing about Hubcap's reachability.
        health::record(StoreSource::Steam, steam_answered);
        if hubcap_client.is_some() {
            health::record(StoreSource::Hubcap, hubcap_answered);
        }
        // Graceful degradation: if the Steam catalog request fails, do not
        // discard the Hubcap results — return the Hubcap-only list instead.
        let steam_items = match steam_res {
            Ok(items) => items,
            Err(e) => {
                crate::desk_log_warn!("store", "Steam catalog failed for '{}': {}", query, e);
                Vec::new()
            }
        };

        // An empty merged list is only an error when every consulted source
        // failed. A source that answered with zero matches keeps "No games
        // found" truthful, and one surviving source keeps the list usable.
        let hubcap_attempted = hubcap_client.is_some();
        if steam_items.is_empty() && hubcap_res.is_empty() {
            if let Some(message) =
                offline_failure_message(steam_answered, hubcap_attempted, hubcap_answered)
            {
                return Err(message.to_string());
            }
        }

        // 2. Create a fast O(1) lookup set of available app IDs on Hubcap.
        // Exact-match fallback: if the textual Hubcap search missed a game that
        // Steam returned with an exact normalized name hit, verify it directly
        // via `has_manifest(app_id)`. This covers any future Hubcap substring
        // edge-cases (punctuation, 400 soft-fail, etc) with at most one extra
        // cheap HEAD-like request for the exact candidate — still fail-open.
        let available_ids: HashSet<u32> = hubcap_res.iter().map(|g| g.app_id).collect();
        // Only probe when a Hubcap client exists and we have at least one exact
        // Steam hit that isn't already marked available. The probes themselves
        // run later, concurrently with the GetItems metadata batch (step 4b):
        // they only flip `has_manifest`, so nothing below has to wait for them.
        let mut exact_missing: Vec<u32> = Vec::new();
        if hubcap_client.is_some() {
            // Collect exact-score candidates (score 0) that lack a manifest flag.
            for item in &steam_items {
                if available_ids.contains(&item.id) {
                    continue;
                }
                if self.calculate_relevance_score(query, &item.name) == 0 {
                    exact_missing.push(item.id);
                    if exact_missing.len() >= 3 {
                        break; // cap probe fan-out
                    }
                }
            }
        }
        let exact_probe_future = async {
            let mut verified: Vec<u32> = Vec::new();
            let Some(client) = hubcap_client.as_ref() else {
                return verified;
            };
            if exact_missing.is_empty() {
                return verified;
            }
            // All probes run in parallel, each with its own short timeout, so a
            // slow Hubcap cannot add each probe's full timeout to the search.
            let mut probes = tokio::task::JoinSet::new();
            for app_id in exact_missing.iter().copied() {
                let client = client.clone();
                probes.spawn(async move {
                    let probe = tokio::time::timeout(
                        Duration::from_millis(EXACT_PROBE_TIMEOUT_MS),
                        client.has_manifest(app_id),
                    )
                    .await;
                    (app_id, probe)
                });
            }
            while let Some(joined) = probes.join_next().await {
                let Ok((app_id, probe)) = joined else {
                    continue;
                };
                match probe {
                    Ok(true) => {
                        crate::desk_log_info!(
                            "store",
                            "Hubcap exact fallback verified manifest for {}",
                            app_id
                        );
                        verified.push(app_id);
                    }
                    Ok(false) => {
                        crate::desk_log_debug!(
                            "store",
                            "Hubcap exact fallback: no manifest for {}",
                            app_id
                        );
                    }
                    Err(_) => {
                        crate::desk_log_warn!(
                            "store",
                            "Hubcap exact fallback timeout for {}",
                            app_id
                        );
                    }
                }
            }
            verified
        };

        let mut unified_list = Vec::new();
        let mut added_ids = HashSet::new();

        // 3. Populate unified list with Steam search results and overlay manifest availability.
        // DRM/Denuvo enrichment is intentionally NOT done here: it is slower Steam appdetails
        // metadata and is fetched by the frontend after first results are already rendered.
        for item in steam_items {
            let has_manifest = available_ids.contains(&item.id);
            unified_list.push(UnifiedStoreGame {
                id: item.id,
                name: item.name.clone(),
                app_id: item.id.to_string(),
                has_manifest,
                has_denuvo: false,
                has_nsfw: false,
                has_delisted: false,
                image_url: item.image_url.clone(),
                hero_image_url: String::new(),
                store_kind: item.item_type.clone().unwrap_or_default(),
                release_date_unix: None,
                original_release_date_unix: None,
                store_url_path: None,
                price: price_from_store_item(&item),
                metascore: metascore_from_store_item(&item),
                controller_support: item.controller_support.clone(),
                platforms: platforms_from_store_item(&item),
                store_categories: None,
                content_descriptor_ids: Vec::new(),
            });
            added_ids.insert(item.id);
        }

        // 4. Fallback: Hubcap matches that are NOT in Steam results are appended
        // (they were never in a Steam catalog checkout, so they arrive untyped).
        // They are collected separately first so the DLC filter below can see the
        // *merged* list in one pass.
        let mut hubcap_extras = Vec::new();
        for hg in hubcap_res {
            if !added_ids.contains(&hg.app_id) {
                hubcap_extras.push(UnifiedStoreGame {
                    id: hg.app_id,
                    name: hg.name,
                    app_id: hg.app_id.to_string(),
                    has_manifest: true,
                    has_denuvo: false,
                    has_nsfw: false,
                    has_delisted: false,
                    image_url: String::new(),
                    hero_image_url: String::new(),
                    store_kind: String::new(),
                    release_date_unix: None,
                    original_release_date_unix: None,
                    store_url_path: None,
                    price: None,
                    metascore: None,
                    controller_support: None,
                    platforms: None,
                    store_categories: None,
                    content_descriptor_ids: Vec::new(),
                });
                added_ids.insert(hg.app_id);
            }
        }
        let steam_result_ids = added_ids.clone();
        unified_list.extend(hubcap_extras);

        // 4a. Cheap pre-filter + cap BEFORE the metadata batch.
        // A generic query ("call of duty") can drag in hundreds of Hubcap tail
        // rows; paying a GetItems chunk for each was the search slowdown. The
        // relevance scorer already decides what step 5 will keep, so rows it
        // would discard as garbage are dropped now, and the rest is capped to
        // what the UI can reasonably paginate through (keeps GetItems at one
        // batch chunk in the common case). Numeric (AppID) queries skip this.
        let is_numeric = query.trim().parse::<u32>().is_ok();
        let score_variants = aliases::expanded_queries(query);
        let best_score = |name: &str| -> usize {
            score_variants
                .iter()
                .map(|variant| self.calculate_relevance_score(variant, name))
                .min()
                .unwrap_or(10000)
        };
        if !is_numeric {
            unified_list.retain(|game| {
                steam_result_ids.contains(&game.id) || best_score(&game.name) < 10000
            });
            if unified_list.len() > MAX_CLASSIFIED_RESULTS {
                let mut keyed: Vec<(usize, UnifiedStoreGame)> = unified_list
                    .into_iter()
                    .map(|game| (best_score(&game.name), game))
                    .collect();
                keyed.sort_by_key(|(score, _)| *score);
                keyed.truncate(MAX_CLASSIFIED_RESULTS);
                unified_list = keyed.into_iter().map(|(_, game)| game).collect();
            }
        }

        // 4b. Structural classification + filtering over the WHOLE merged list.
        // One batched GetItems call (~50 ids per call, process-cached) provides
        // the classifiers (DLC/NSFW/delisted) AND the release dates for ordering
        // in one shot. "Unknown" metadata always keeps the row.
        let meta_future = async {
            if unified_list.is_empty() {
                return HashMap::new();
            }
            let all_ids: Vec<u32> = unified_list.iter().map(|game| game.id).collect();
            store_items::fetch_store_items_for_country(all_ids, steam_country_code).await
        };
        let (meta_map, exact_verified) = tokio::join!(meta_future, exact_probe_future);
        if !exact_verified.is_empty() {
            for game in unified_list.iter_mut() {
                if exact_verified.contains(&game.id) {
                    game.has_manifest = true;
                }
            }
        }
        if !unified_list.is_empty() {
            // Tag every row first: the NSFW/delisted flags feed the UI's
            // marker borders, so rows that survive the filters must carry
            // them; hidden rows are tagged too (harmless) because tagging and
            // filtering share the same metadata pass.
            for game in unified_list.iter_mut() {
                let meta = meta_map.get(&game.id).cloned().unwrap_or_default();
                game.has_nsfw = store_items::is_nsfw(&meta, &game.name);
                game.has_delisted = meta.is_delisted;
                if !meta.kind.is_empty() {
                    game.store_kind = meta.kind.clone();
                }
                game.release_date_unix = meta.release_date_unix.or(game.release_date_unix);
                game.original_release_date_unix = meta
                    .original_release_date_unix
                    .or(game.original_release_date_unix);
                game.store_url_path = meta
                    .store_url_path
                    .clone()
                    .or_else(|| game.store_url_path.clone());
                if let Some(url) = meta
                    .library_capsule_url
                    .as_ref()
                    .filter(|url| !url.trim().is_empty())
                {
                    game.image_url = url.clone();
                }
                if let Some(url) = meta
                    .hero_image_url
                    .as_ref()
                    .filter(|url| !url.trim().is_empty())
                {
                    game.hero_image_url = url.clone();
                }
                game.platforms = Some(platforms_from_store_meta(&meta));
                game.store_categories = Some(categories_from_store_meta(&meta));
                game.content_descriptor_ids = meta.content_descriptor_ids.clone();
                if game.price.is_none() {
                    game.price = price_from_store_meta(&meta);
                }
            }

            let mut dlc_filtered = 0usize;
            let mut nsfw_filtered = 0usize;
            let mut delisted_filtered = 0usize;
            let mut hardware_filtered = 0usize;
            unified_list.retain(|game| {
                let meta = meta_map.get(&game.id).cloned().unwrap_or_default();
                if is_hardware_app(game.id, &meta.kind) {
                    hardware_filtered += 1;
                    return false;
                }
                if !show_store_dlcs && store_items::is_dlc_like(&meta) {
                    dlc_filtered += 1;
                    return false;
                }
                if !show_store_nsfw && store_items::is_nsfw(&meta, &game.name) {
                    nsfw_filtered += 1;
                    return false;
                }
                if !show_store_delisted && meta.is_delisted {
                    delisted_filtered += 1;
                    return false;
                }
                true
            });
            if dlc_filtered + nsfw_filtered + delisted_filtered + hardware_filtered > 0 {
                crate::desk_log_debug!(
                    "store",
                    "Filters for '{}': dropped {} DLC + {} NSFW + {} delisted + {} hardware row(s)",
                    query,
                    dlc_filtered,
                    nsfw_filtered,
                    delisted_filtered,
                    hardware_filtered
                );
            }
        }

        // 5. Clustered ordering: relevance TIER first, release date within
        // the tier. The scorer's numeric ranges define natural clusters —
        // exact (0), prefix (<100), substring (<1000), fuzzy (<10000) — and
        // sorting newest-first *inside* each tier keeps franchise members in
        // a contiguous, date-ordered block: "nba 2k" yields
        // [NBA 2K27, NBA 2K26, NBA 2K25, …] instead of being interleaved with
        // unrelated recent games. Step 4a already dropped score-10000 rows.
        if !is_numeric {
            let mut scored_items: Vec<(usize, UnifiedStoreGame)> = unified_list
                .into_iter()
                .map(|item| (best_score(&item.name), item))
                .collect();

            let tier_of = |score: usize| -> usize {
                match score {
                    0 => 0,
                    1..=99 => 1,
                    100..=999 => 2,
                    _ => 3,
                }
            };
            let release_of = |id: u32| -> i64 {
                meta_map
                    .get(&id)
                    .and_then(|meta| meta.release_date_unix)
                    .unwrap_or(0)
            };
            scored_items.sort_by(|a, b| {
                tier_of(a.0)
                    .cmp(&tier_of(b.0))
                    .then_with(|| release_of(b.1.id).cmp(&release_of(a.1.id)))
                    .then_with(|| a.0.cmp(&b.0))
            });

            Ok(scored_items.into_iter().map(|(_, item)| item).collect())
        } else {
            // If it is an App ID, exact or substring matches on digits are kept, no string sorting needed
            Ok(unified_list)
        }
    }
}

/// Diagnosis for a search whose merged result list stayed empty.
///
/// Returns `None` whenever a consulted source answered: an empty list is then
/// a genuine "no matches", which the UI must keep reporting as such. The
/// message differs only by whether Hubcap was part of this search at all.
///
/// A source that answered with zero matches is a genuine empty catalog even
/// when the other source failed. Hubcap answering empty while Steam is down
/// therefore still shows "No games found": the list is truthful for the source
/// that replied, and inventing an outage for it would be wrong.
fn offline_failure_message(
    steam_answered: bool,
    hubcap_attempted: bool,
    hubcap_answered: bool,
) -> Option<&'static str> {
    if steam_answered || hubcap_answered {
        return None;
    }
    if hubcap_attempted {
        Some("Steam and Hubcap are unreachable. Check the internet connection and try again.")
    } else {
        Some("Steam is unreachable. Check the internet connection and try again.")
    }
}

/// Known Steam hardware SKUs (Steam Deck, Valve Index, Steam Controller,
/// Steam Link, docks) that are not downloadable games and should never clutter
/// Store search or front-page results.
const HARDWARE_APP_IDS: &[u32] = &[
    353_370,   // Steam Controller
    353_380,   // Steam Link
    530_890,   // Steam Controller Wireless Receiver
    1_059_530, // Valve Index Headset
    1_059_550, // Valve Index Controllers
    1_059_570, // Valve Index Base Station
    1_059_580, // Valve Index VR Kit
    1_059_790, // Valve Index Headset + Controllers
    1_675_200, // Steam Deck
    1_902_490, // Steam Deck Docking Station
];

pub(crate) fn is_hardware_app(app_id: u32, kind: &str) -> bool {
    kind.eq_ignore_ascii_case("hardware") || HARDWARE_APP_IDS.contains(&app_id)
}

#[cfg(test)]
mod tests {
    use super::{is_hardware_app, offline_failure_message};

    const BOTH_UNREACHABLE: &str =
        "Steam and Hubcap are unreachable. Check the internet connection and try again.";
    const STEAM_UNREACHABLE: &str =
        "Steam is unreachable. Check the internet connection and try again.";

    #[test]
    fn offline_when_no_source_answered() {
        assert_eq!(
            offline_failure_message(false, true, false),
            Some(BOTH_UNREACHABLE)
        );
        assert_eq!(
            offline_failure_message(false, false, false),
            Some(STEAM_UNREACHABLE)
        );
    }

    #[test]
    fn answered_sources_keep_empty_results_truthful() {
        assert_eq!(offline_failure_message(true, true, false), None);
        assert_eq!(offline_failure_message(false, true, true), None);
        assert_eq!(offline_failure_message(true, false, false), None);
    }

    #[test]
    fn hardware_filter_catches_known_skus_and_hardware_kind() {
        assert!(is_hardware_app(1_675_200, "game"));
        assert!(is_hardware_app(999_999, "hardware"));
        assert!(!is_hardware_app(620, "game"));
    }
}

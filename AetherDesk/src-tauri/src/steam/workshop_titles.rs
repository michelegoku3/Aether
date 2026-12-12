use crate::providers::http;
use serde::Deserialize;
use std::collections::HashMap;

const TITLE_LOOKUP_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";
const TITLE_LOOKUP_TIMEOUT_SECONDS: u64 = 5;
const MAX_IDS_PER_REQUEST: usize = 100;

#[derive(Debug, Deserialize)]
struct TitleEnvelope {
    response: Option<TitleResponse>,
}

#[derive(Debug, Deserialize)]
struct TitleResponse {
    #[serde(default)]
    publishedfiledetails: Vec<PublishedFileDetail>,
}

#[derive(Debug, Deserialize)]
struct PublishedFileDetail {
    publishedfileid: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    hcontent_file: Option<String>,
    #[serde(default)]
    result: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedFileMeta {
    pub title: Option<String>,
    pub manifest_gid: Option<u64>,
}

/// Resolves Workshop item titles and `hcontent_file` manifest GIDs through
/// Steam's public published-file API in batches of 100.
pub async fn fetch_published_file_meta(
    workshop_ids: Vec<u64>,
) -> Result<HashMap<u64, PublishedFileMeta>, String> {
    let mut unique_ids = workshop_ids;
    unique_ids.sort_unstable();
    unique_ids.dedup();
    if unique_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let client = http::shared_client(TITLE_LOOKUP_TIMEOUT_SECONDS);
    let mut meta = HashMap::new();
    for chunk in unique_ids.chunks(MAX_IDS_PER_REQUEST) {
        let mut form = Vec::with_capacity(chunk.len() + 1);
        form.push(("itemcount".to_string(), chunk.len().to_string()));
        for (index, workshop_id) in chunk.iter().enumerate() {
            form.push((
                format!("publishedfileids[{index}]"),
                workshop_id.to_string(),
            ));
        }

        let response = client
            .post(TITLE_LOOKUP_URL)
            .form(&form)
            .send()
            .await
            .map_err(|error| format!("Steam Workshop metadata lookup failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "Steam Workshop metadata lookup returned HTTP {}",
                response.status()
            ));
        }
        let envelope = response.json::<TitleEnvelope>().await.map_err(|error| {
            format!("Steam Workshop metadata lookup returned invalid JSON: {error}")
        })?;
        meta.extend(collect_meta(envelope));
    }

    Ok(meta)
}

/// Resolves Workshop item titles through Steam's public published-file API.
///
/// Titles are not stored in `appworkshop_*.acf`; the report needs one batch
/// lookup to show a useful name instead of only the numeric ID. The endpoint is
/// public and does not consume Hubcap quota. A failed lookup is non-fatal: the
/// report falls back to `Mod #<id>`.
pub async fn fetch_titles(workshop_ids: Vec<u64>) -> Result<HashMap<u64, String>, String> {
    let meta = fetch_published_file_meta(workshop_ids).await?;
    Ok(meta
        .into_iter()
        .filter_map(|(id, item)| item.title.map(|title| (id, title)))
        .collect())
}

fn collect_meta(envelope: TitleEnvelope) -> HashMap<u64, PublishedFileMeta> {
    let Some(response) = envelope.response else {
        return HashMap::new();
    };
    response
        .publishedfiledetails
        .into_iter()
        .filter_map(|detail| {
            if detail.result.unwrap_or(1) != 1 {
                return None;
            }
            let workshop_id = detail.publishedfileid.parse::<u64>().ok()?;
            let title = detail
                .title
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
            let manifest_gid = detail
                .hcontent_file
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|gid| *gid > 0);
            Some((
                workshop_id,
                PublishedFileMeta {
                    title,
                    manifest_gid,
                },
            ))
        })
        .collect()
}

#[cfg(test)]
fn collect_titles(envelope: TitleEnvelope) -> HashMap<u64, String> {
    collect_meta(envelope)
        .into_iter()
        .filter_map(|(id, item)| item.title.map(|title| (id, title)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn collects_titles_and_skips_failed_or_empty_entries() {
        let envelope: TitleEnvelope = serde_json::from_value(json!({
            "response": {
                "publishedfiledetails": [
                    {
                        "publishedfileid": "3809288964",
                        "title": "Uniforms of the Realm",
                        "result": 1
                    },
                    {
                        "publishedfileid": "111",
                        "title": "Hidden because result is zero",
                        "result": 0
                    },
                    {
                        "publishedfileid": "222",
                        "title": "   ",
                        "result": 1
                    }
                ]
            }
        }))
        .unwrap();

        let titles = collect_titles(envelope);

        assert_eq!(
            titles.get(&3809288964).map(String::as_str),
            Some("Uniforms of the Realm")
        );
        assert_eq!(titles.len(), 1);
    }

    #[test]
    fn missing_response_is_an_empty_lookup() {
        let envelope: TitleEnvelope = serde_json::from_value(json!({})).unwrap();

        assert!(collect_titles(envelope).is_empty());
    }

    #[test]
    fn collects_manifest_gid_and_title_metadata() {
        let envelope: TitleEnvelope = serde_json::from_value(json!({
            "response": {
                "publishedfiledetails": [
                    {
                        "publishedfileid": "3809288964",
                        "title": "Uniforms of the Realm",
                        "hcontent_file": "5783041166523199015",
                        "result": 1
                    },
                    {
                        "publishedfileid": "3809288965",
                        "title": "Legacy Without Gid",
                        "hcontent_file": "0",
                        "result": 1
                    }
                ]
            }
        }))
        .unwrap();

        let meta = collect_meta(envelope);
        let first = meta.get(&3809288964).unwrap();
        assert_eq!(first.title.as_deref(), Some("Uniforms of the Realm"));
        assert_eq!(first.manifest_gid, Some(5783041166523199015));

        let second = meta.get(&3809288965).unwrap();
        assert_eq!(second.title.as_deref(), Some("Legacy Without Gid"));
        assert_eq!(second.manifest_gid, None);
    }
}

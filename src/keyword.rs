use clap::ValueEnum;
use serde_json::{json, Value};

use crate::client::GoogleAdsClient;
use crate::error::GoogleAdsError;
use crate::format;

/// Per-request page size cap. The API accepts larger pages, but chunking keeps
/// each request bounded while pagination accumulates up to the caller's limit.
const PAGE_CHUNK: usize = 1000;

/// Networks accepted by `generateKeywordIdeas`.
#[derive(Clone, Copy, ValueEnum)]
pub enum KeywordPlanNetwork {
    GoogleSearch,
    GoogleSearchAndPartners,
}

impl KeywordPlanNetwork {
    /// API enum value sent in the request body.
    pub fn as_api(self) -> &'static str {
        match self {
            Self::GoogleSearch => "GOOGLE_SEARCH",
            Self::GoogleSearchAndPartners => "GOOGLE_SEARCH_AND_PARTNERS",
        }
    }

    /// Parse a network from a free-form string (used by the MCP tool). Accepts
    /// API enums (`GOOGLE_SEARCH`) and CLI tokens (`google-search`). Empty maps
    /// to the default `GoogleSearch`.
    pub fn from_api_str(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_uppercase().replace('-', "_").as_str() {
            "" | "GOOGLE_SEARCH" => Ok(Self::GoogleSearch),
            "GOOGLE_SEARCH_AND_PARTNERS" => Ok(Self::GoogleSearchAndPartners),
            other => Err(format!(
                "unknown keyword plan network '{other}' (expected GOOGLE_SEARCH or GOOGLE_SEARCH_AND_PARTNERS)"
            )),
        }
    }
}

impl std::fmt::Display for KeywordPlanNetwork {
    /// Matches the kebab-case `ValueEnum` token so `clap`'s `default_value_t`
    /// renders a valid possible value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token = match self {
            Self::GoogleSearch => "google-search",
            Self::GoogleSearchAndPartners => "google-search-and-partners",
        };
        f.write_str(token)
    }
}

/// A keyword idea request before pagination. Borrows its inputs so both the CLI
/// and the MCP handler can build one from their own owned arguments.
pub struct KeywordIdeasRequest<'a> {
    pub keywords: &'a [String],
    pub url: Option<&'a str>,
    pub language: Option<&'a str>,
    pub geo_targets: &'a [String],
    pub network: KeywordPlanNetwork,
    pub include_adult: bool,
    pub limit: usize,
}

impl KeywordIdeasRequest<'_> {
    /// Build the request body shared across pages (no `pageSize`/`pageToken`).
    fn base_payload(&self) -> Result<serde_json::Map<String, Value>, GoogleAdsError> {
        let mut base = serde_json::Map::new();
        base.insert(
            "keywordPlanNetwork".to_owned(),
            Value::String(self.network.as_api().to_owned()),
        );
        if self.include_adult {
            base.insert("includeAdultKeywords".to_owned(), Value::Bool(true));
        }
        if let Some(language) = self.language {
            base.insert("language".to_owned(), Value::String(language.to_owned()));
        }
        if !self.geo_targets.is_empty() {
            base.insert(
                "geoTargetConstants".to_owned(),
                Value::Array(
                    self.geo_targets
                        .iter()
                        .map(|g| Value::String(g.clone()))
                        .collect(),
                ),
            );
        }

        let (seed_key, seed_value) = build_seed(self.keywords, self.url)?;
        base.insert(seed_key, seed_value);

        Ok(base)
    }
}

/// Select the seed oneof from the provided keywords and/or URL.
fn build_seed(keywords: &[String], url: Option<&str>) -> Result<(String, Value), GoogleAdsError> {
    let keywords: Vec<Value> = keywords
        .iter()
        .map(|k| k.trim())
        .filter(|k| !k.is_empty())
        .map(|k| Value::String(k.to_owned()))
        .collect();
    let url = url.map(str::trim).filter(|u| !u.is_empty());

    match (keywords.is_empty(), url) {
        (true, None) => Err(GoogleAdsError::InvalidArgument(
            "at least one keyword or a url seed is required".to_owned(),
        )),
        (false, None) => Ok(("keywordSeed".to_owned(), json!({ "keywords": keywords }))),
        (true, Some(url)) => Ok(("urlSeed".to_owned(), json!({ "url": url }))),
        (false, Some(url)) => Ok((
            "keywordAndUrlSeed".to_owned(),
            json!({ "url": url, "keywords": keywords }),
        )),
    }
}

/// Generate keyword ideas, following pagination until `limit` results are
/// collected (or the API runs out), then returning rows sorted by average
/// monthly searches in descending order and truncated to `limit`.
pub async fn generate(
    client: &GoogleAdsClient,
    customer_id: &str,
    request: &KeywordIdeasRequest<'_>,
) -> Result<Vec<Value>, GoogleAdsError> {
    let base = request.base_payload()?;
    let limit = request.limit.max(1);

    let mut rows: Vec<Value> = Vec::new();
    let mut page_token: Option<String> = None;

    loop {
        let mut payload = base.clone();
        let remaining = limit.saturating_sub(rows.len());
        let page_size = remaining.clamp(1, PAGE_CHUNK);
        payload.insert(
            "pageSize".to_owned(),
            Value::Number((page_size as u64).into()),
        );
        if let Some(token) = &page_token {
            payload.insert("pageToken".to_owned(), Value::String(token.clone()));
        }

        let response = client
            .generate_keyword_ideas(customer_id, Value::Object(payload))
            .await?;

        rows.extend(format::flatten_keyword_ideas(&response));

        page_token = response
            .get("nextPageToken")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if rows.len() >= limit || page_token.is_none() {
            break;
        }
    }

    format::sort_by_avg_monthly_searches_desc(&mut rows);
    rows.truncate(limit);
    Ok(rows)
}

/// Build a single-page request payload for raw `--raw` inspection. Pagination is
/// intentionally skipped so the unmodified API response can be returned as-is.
pub fn raw_payload(request: &KeywordIdeasRequest<'_>) -> Result<Value, GoogleAdsError> {
    Ok(Value::Object(request.base_payload()?))
}

/// Normalize a language constant: accepts a numeric criterion ID (`1000`) or a
/// full resource name (`languageConstants/1000`) and returns the resource name.
pub fn normalize_language_constant(value: &str) -> Result<String, String> {
    normalize_constant(value, "languageConstants")
}

/// Normalize a geo target constant: accepts a numeric criterion ID (`2392`) or a
/// full resource name (`geoTargetConstants/2392`) and returns the resource name.
pub fn normalize_geo_target_constant(value: &str) -> Result<String, String> {
    normalize_constant(value, "geoTargetConstants")
}

fn normalize_constant(value: &str, prefix: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{prefix} value must not be empty"));
    }

    let resource_prefix = format!("{prefix}/");
    if let Some(id) = trimmed.strip_prefix(&resource_prefix) {
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(trimmed.to_owned());
        }
        return Err(format!("invalid {prefix} resource name: {trimmed}"));
    }

    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(format!("{prefix}/{trimmed}"));
    }

    Err(format!(
        "{prefix} must be a numeric criterion ID (e.g. 2392) or a resource name (e.g. {prefix}/2392)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_seed_only() {
        let kws = vec!["ai video".to_owned(), "  ".to_owned(), "editor".to_owned()];
        let (key, value) = build_seed(&kws, None).unwrap();
        assert_eq!(key, "keywordSeed");
        assert_eq!(value, json!({ "keywords": ["ai video", "editor"] }));
    }

    #[test]
    fn url_seed_only() {
        let (key, value) = build_seed(&[], Some("https://example.com")).unwrap();
        assert_eq!(key, "urlSeed");
        assert_eq!(value, json!({ "url": "https://example.com" }));
    }

    #[test]
    fn keyword_and_url_seed() {
        let kws = vec!["ai video".to_owned()];
        let (key, value) = build_seed(&kws, Some("https://example.com")).unwrap();
        assert_eq!(key, "keywordAndUrlSeed");
        assert_eq!(
            value,
            json!({ "url": "https://example.com", "keywords": ["ai video"] })
        );
    }

    #[test]
    fn empty_seed_is_error() {
        let empty = vec!["   ".to_owned()];
        assert!(build_seed(&empty, Some("   ")).is_err());
        assert!(build_seed(&[], None).is_err());
    }

    #[test]
    fn base_payload_shape() {
        let kws = vec!["ai video".to_owned()];
        let geos = vec!["geoTargetConstants/2392".to_owned()];
        let request = KeywordIdeasRequest {
            keywords: &kws,
            url: None,
            language: Some("languageConstants/1000"),
            geo_targets: &geos,
            network: KeywordPlanNetwork::GoogleSearch,
            include_adult: false,
            limit: 50,
        };
        let payload = request.base_payload().unwrap();
        assert_eq!(payload["keywordPlanNetwork"], json!("GOOGLE_SEARCH"));
        assert_eq!(payload["language"], json!("languageConstants/1000"));
        assert_eq!(
            payload["geoTargetConstants"],
            json!(["geoTargetConstants/2392"])
        );
        assert_eq!(payload["keywordSeed"], json!({ "keywords": ["ai video"] }));
        assert!(!payload.contains_key("includeAdultKeywords"));
    }

    #[test]
    fn normalize_language_accepts_id_and_resource() {
        assert_eq!(
            normalize_language_constant("1000").unwrap(),
            "languageConstants/1000"
        );
        assert_eq!(
            normalize_language_constant("languageConstants/1005").unwrap(),
            "languageConstants/1005"
        );
        assert!(normalize_language_constant("ja").is_err());
        assert!(normalize_language_constant("languageConstants/abc").is_err());
    }

    #[test]
    fn normalize_geo_accepts_id_and_resource() {
        assert_eq!(
            normalize_geo_target_constant("2392").unwrap(),
            "geoTargetConstants/2392"
        );
        assert_eq!(
            normalize_geo_target_constant("geoTargetConstants/2392").unwrap(),
            "geoTargetConstants/2392"
        );
        assert!(normalize_geo_target_constant("japan").is_err());
    }

    #[test]
    fn network_parsing_is_lenient() {
        assert!(matches!(
            KeywordPlanNetwork::from_api_str("").unwrap(),
            KeywordPlanNetwork::GoogleSearch
        ));
        assert!(matches!(
            KeywordPlanNetwork::from_api_str("google-search").unwrap(),
            KeywordPlanNetwork::GoogleSearch
        ));
        assert!(matches!(
            KeywordPlanNetwork::from_api_str("GOOGLE_SEARCH_AND_PARTNERS").unwrap(),
            KeywordPlanNetwork::GoogleSearchAndPartners
        ));
        assert!(KeywordPlanNetwork::from_api_str("bing").is_err());
    }

    #[test]
    fn network_display_matches_value_enum_token() {
        assert_eq!(
            KeywordPlanNetwork::GoogleSearch.to_string(),
            "google-search"
        );
        assert_eq!(
            KeywordPlanNetwork::GoogleSearchAndPartners.to_string(),
            "google-search-and-partners"
        );
    }
}

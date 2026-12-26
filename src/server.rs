use std::sync::Arc;

use rmcp::handler::server::router::tool::{ToolRoute, ToolRouter};
use rmcp::model::{CallToolResult, Content, ServerCapabilities, ServerInfo, Tool};
use rmcp::{tool, tool_handler, tool_router, ErrorData, ServerHandler};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::client::GoogleAdsClient;
use crate::format;
use crate::ids;
use crate::keyword;
use crate::query::GaqlQuery;

const GAQL_RESOURCES: &str = include_str!("gaql_resources.json");

fn keyword_ideas_description() -> String {
    r"Generates keyword ideas with search volume, competition, and top-of-page bid ranges (Keyword Planner / generateKeywordIdeas).

Provide at least one seed: `keywords` (a list of seed phrases) and/or `url` (a page to derive keywords from). They can be combined.

### Targeting
- `language`: criterion ID or resource name, e.g. `1000` or `languageConstants/1000`. 1005 = Japanese, 1000 = English.
- `geo_targets`: criterion IDs or resource names, e.g. `[2392]` or `[geoTargetConstants/2392]`. 2392 = Japan, 2840 = United States.
- `network`: `GOOGLE_SEARCH` (default) or `GOOGLE_SEARCH_AND_PARTNERS`.

### Output
Rows sorted by average monthly searches (descending). Bid values are in micros (1,000,000 micros = one currency unit). `avg_monthly_searches` is null when the API reports no volume for that idea."
        .to_string()
}

fn search_description() -> String {
    format!(
        r"Fetches data from the Google Ads API using GAQL (Google Ads Query Language).

### Hints
- Language Grammar: https://developers.google.com/google-ads/api/docs/query/grammar
- All resources and descriptions: https://developers.google.com/google-ads/api/fields/v21/overview
- For Conversion issues try looking in offline_conversion_upload_conversion_action_summary

### Hint for customer_id
- Should be a string of numbers without punctuation
- If presented as 123-456-7890, remove hyphens and use 1234567890

### Hints for Dates
- All dates must be in YYYY-MM-DD format with dashes
- Date literals from the Grammar must NEVER be used
- Date ranges must be finite with start and end dates

### Hints for limits
- Requests to resource change_event must specify a LIMIT <= 10000

### Hints for conversions questions
- https://developers.google.com/google-ads/api/docs/conversions/upload-summaries

### Available fields
What follows is a table of resources and their selectable fields (fields), filterable fields (used in the condition) and sortable fields (use in the ordering).
Fields are comma separated, the whole field must be used, wildcards and partial fields are not allowed.
All fields must come from this table and be prefixed with the resource being searched.
{GAQL_RESOURCES}"
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchParams {
    /// The customer ID (numbers only, no hyphens). Example: "1234567890"
    pub customer_id: String,
    /// The fields to fetch. Must be fully qualified field names from the resources table.
    pub fields: Vec<String>,
    /// The resource to query. Example: `campaign`, `ad_group`, `ad_group_ad`
    pub resource: String,
    /// Conditions to filter data, combined using AND clauses.
    #[serde(default)]
    pub conditions: Option<Vec<String>>,
    /// Ordering specification. Example: `metrics.clicks DESC`
    #[serde(default)]
    pub orderings: Option<Vec<String>>,
    /// Maximum number of rows to return.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct KeywordIdeasParams {
    /// The customer ID (numbers only, no hyphens). Example: "1234567890"
    pub customer_id: String,
    /// Seed keywords to expand. At least one keyword or a `url` is required.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Seed URL/page to derive keywords from (combinable with `keywords`).
    #[serde(default)]
    pub url: Option<String>,
    /// Language: criterion ID or resource name. Example: "1000" or "languageConstants/1000". 1005 = Japanese.
    #[serde(default)]
    pub language: Option<String>,
    /// Geo targets: criterion IDs or resource names. Example: ["2392"] or ["geoTargetConstants/2392"]. 2392 = Japan.
    #[serde(default)]
    pub geo_targets: Vec<String>,
    /// Network: "GOOGLE_SEARCH" (default) or "GOOGLE_SEARCH_AND_PARTNERS".
    #[serde(default)]
    pub network: Option<String>,
    /// Include adult keywords.
    #[serde(default)]
    pub include_adult: bool,
    /// Maximum number of ideas to return (sorted by avg monthly searches desc). Default 100.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Clone)]
pub struct GadsServer {
    client: Arc<GoogleAdsClient>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl GadsServer {
    pub async fn new() -> Result<Self, crate::error::GoogleAdsError> {
        let client = GoogleAdsClient::new().await?;
        let mut router = Self::tool_router();

        // Register the search tool with a dynamic description containing GAQL field reference.
        let search_schema = schemars::schema_for!(SearchParams);
        let schema_obj = match search_schema.to_value() {
            serde_json::Value::Object(obj) => obj,
            _ => serde_json::Map::new(),
        };

        let client_arc = Arc::new(client);
        let client_for_search = Arc::clone(&client_arc);

        router.add_route(ToolRoute::new_dyn(
            Tool::new("search", search_description(), Arc::new(schema_obj)),
            move |context| {
                let client = Arc::clone(&client_for_search);
                Box::pin(async move { handle_search(&client, context.arguments).await })
            },
        ));

        // Register the keyword ideas tool (Keyword Planner / generateKeywordIdeas).
        let keyword_schema = schemars::schema_for!(KeywordIdeasParams);
        let keyword_schema_obj = match keyword_schema.to_value() {
            serde_json::Value::Object(obj) => obj,
            _ => serde_json::Map::new(),
        };
        let client_for_keyword = Arc::clone(&client_arc);

        router.add_route(ToolRoute::new_dyn(
            Tool::new(
                "generate_keyword_ideas",
                keyword_ideas_description(),
                Arc::new(keyword_schema_obj),
            ),
            move |context| {
                let client = Arc::clone(&client_for_keyword);
                Box::pin(async move { handle_keyword_ideas(&client, context.arguments).await })
            },
        ));

        Ok(Self {
            client: client_arc,
            tool_router: router,
        })
    }

    #[tool(
        description = "Returns IDs of customers directly accessible by the user authenticating the call."
    )]
    async fn list_accessible_customers(&self) -> Result<CallToolResult, ErrorData> {
        let customer_ids = self
            .client
            .list_accessible_customers()
            .await
            .map_err(ErrorData::from)?;

        let output = if customer_ids.is_empty() {
            "No accessible customers found.".to_string()
        } else {
            customer_ids.join("\n")
        };

        Ok(CallToolResult::success(vec![Content::text(output)]))
    }
}

async fn handle_search(
    client: &GoogleAdsClient,
    arguments: Option<serde_json::Map<String, serde_json::Value>>,
) -> Result<CallToolResult, ErrorData> {
    let args =
        arguments.ok_or_else(|| ErrorData::invalid_params("search requires arguments", None))?;

    let params: SearchParams = serde_json::from_value(serde_json::Value::Object(args))
        .map_err(|e| ErrorData::invalid_params(format!("invalid search parameters: {e}"), None))?;

    let query = GaqlQuery {
        fields: &params.fields,
        resource: &params.resource,
        conditions: params.conditions.as_deref(),
        orderings: params.orderings.as_deref(),
        limit: params.limit,
    };

    let gaql = query.build().map_err(ErrorData::from)?;
    tracing::info!(query = %gaql, "executing GAQL search");
    let customer_id =
        ids::normalize_customer_id(&params.customer_id, "customer_id").map_err(ErrorData::from)?;

    let response = client
        .search_stream(&customer_id, &gaql)
        .await
        .map_err(ErrorData::from)?;

    let rows = format::flatten_search_response(&response).map_err(ErrorData::from)?;
    let output = format::format_rows_as_text(&rows);

    Ok(CallToolResult::success(vec![Content::text(output)]))
}

async fn handle_keyword_ideas(
    client: &GoogleAdsClient,
    arguments: Option<serde_json::Map<String, serde_json::Value>>,
) -> Result<CallToolResult, ErrorData> {
    let args = arguments.ok_or_else(|| {
        ErrorData::invalid_params("generate_keyword_ideas requires arguments", None)
    })?;

    let params: KeywordIdeasParams = serde_json::from_value(serde_json::Value::Object(args))
        .map_err(|e| {
            ErrorData::invalid_params(format!("invalid keyword idea parameters: {e}"), None)
        })?;

    let customer_id =
        ids::normalize_customer_id(&params.customer_id, "customer_id").map_err(ErrorData::from)?;

    let language = match params.language.as_deref() {
        Some(value) => Some(
            keyword::normalize_language_constant(value)
                .map_err(|e| ErrorData::invalid_params(e, None))?,
        ),
        None => None,
    };

    let mut geo_targets = Vec::with_capacity(params.geo_targets.len());
    for geo in &params.geo_targets {
        geo_targets.push(
            keyword::normalize_geo_target_constant(geo)
                .map_err(|e| ErrorData::invalid_params(e, None))?,
        );
    }

    let network =
        keyword::KeywordPlanNetwork::from_api_str(params.network.as_deref().unwrap_or(""))
            .map_err(|e| ErrorData::invalid_params(e, None))?;

    let request = keyword::KeywordIdeasRequest {
        keywords: &params.keywords,
        url: params.url.as_deref(),
        language: language.as_deref(),
        geo_targets: &geo_targets,
        network,
        include_adult: params.include_adult,
        limit: params.limit.unwrap_or(100) as usize,
    };

    tracing::info!(customer_id = %customer_id, "generating keyword ideas");
    let rows = keyword::generate(client, &customer_id, &request)
        .await
        .map_err(ErrorData::from)?;

    let output = format::format_rows_as_text(&rows);
    Ok(CallToolResult::success(vec![Content::text(output)]))
}

#[tool_handler]
impl ServerHandler for GadsServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            instructions: Some(
                "Google Ads MCP Server. Query Google Ads data using GAQL, generate keyword ideas with search volume (Keyword Planner), and list accessible customer accounts.".into(),
            ),
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
}

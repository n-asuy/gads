use serde_json::Value;

use crate::error::GoogleAdsError;

/// Extract and flatten results from a `searchStream` REST response.
///
/// The response is a JSON array of batches:
/// ```json
/// [
///   {
///     "results": [ { "campaign": { "name": "..." }, "metrics": { ... } }, ... ],
///     "fieldMask": "campaign.name,metrics.clicks"
///   }
/// ]
/// ```
///
/// Each row is flattened using the `field_mask` paths into `{ "campaign.name": "...", "metrics.clicks": 42 }`.
pub fn flatten_search_response(response: &Value) -> Result<Vec<Value>, GoogleAdsError> {
    let batches = response.as_array().ok_or_else(|| {
        GoogleAdsError::InvalidResponse("searchStream response is not an array".into())
    })?;

    let mut rows = Vec::new();

    for batch in batches {
        let field_paths: Vec<&str> = batch["fieldMask"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| s.split(',').collect())
            .unwrap_or_default();

        if let Some(results) = batch["results"].as_array() {
            for row in results {
                let mut flat = serde_json::Map::new();
                for path in &field_paths {
                    flat.insert(path.to_string(), resolve_path(row, path));
                }
                rows.push(Value::Object(flat));
            }
        }
    }

    Ok(rows)
}

/// Resolve a dotted path like `"campaign.name"` against nested JSON.
fn resolve_path(value: &Value, path: &str) -> Value {
    let mut current = value;
    for segment in path.split('.') {
        match current.get(segment) {
            Some(v) => current = v,
            None => return Value::Null,
        }
    }
    current.clone()
}

/// Flatten a `generateKeywordIdeas` REST response into normalized rows.
///
/// Each result becomes a flat object:
/// ```json
/// {
///   "text": "ai video generator",
///   "avg_monthly_searches": 1000,
///   "competition": "LOW",
///   "competition_index": 25,
///   "low_top_of_page_bid_micros": 100000,
///   "high_top_of_page_bid_micros": 500000
/// }
/// ```
///
/// Integer metrics that the API encodes as JSON strings (int64) are parsed into
/// numbers; missing metrics become `null`. Bids stay in micros (1,000,000 micros
/// = one currency unit) to avoid assuming the account currency.
pub fn flatten_keyword_ideas(response: &Value) -> Vec<Value> {
    let Some(results) = response.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };

    results
        .iter()
        .map(|result| {
            let text = result
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let metrics = result.get("keywordIdeaMetrics");

            let mut row = serde_json::Map::new();
            row.insert("text".to_string(), Value::String(text.to_owned()));
            row.insert(
                "avg_monthly_searches".to_string(),
                metric_int(metrics, "avgMonthlySearches"),
            );
            row.insert(
                "competition".to_string(),
                metrics
                    .and_then(|m| m.get("competition"))
                    .and_then(Value::as_str)
                    .map(|s| Value::String(s.to_owned()))
                    .unwrap_or(Value::Null),
            );
            row.insert(
                "competition_index".to_string(),
                metric_int(metrics, "competitionIndex"),
            );
            row.insert(
                "low_top_of_page_bid_micros".to_string(),
                metric_int(metrics, "lowTopOfPageBidMicros"),
            );
            row.insert(
                "high_top_of_page_bid_micros".to_string(),
                metric_int(metrics, "highTopOfPageBidMicros"),
            );
            Value::Object(row)
        })
        .collect()
}

/// Read an int64-ish metric that the API may encode as a JSON string or number.
fn metric_int(metrics: Option<&Value>, key: &str) -> Value {
    let Some(raw) = metrics.and_then(|m| m.get(key)) else {
        return Value::Null;
    };
    match raw {
        Value::Number(_) => raw.clone(),
        Value::String(s) => s
            .parse::<i64>()
            .map(|n| Value::Number(n.into()))
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// Sort keyword idea rows by `avg_monthly_searches` descending, with rows that
/// have no volume placed last. Stable, so equal-volume rows keep API order.
pub fn sort_by_avg_monthly_searches_desc(rows: &mut [Value]) {
    rows.sort_by(|a, b| {
        let av = a.get("avg_monthly_searches").and_then(Value::as_i64);
        let bv = b.get("avg_monthly_searches").and_then(Value::as_i64);
        match (av, bv) {
            (Some(a), Some(b)) => b.cmp(&a),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });
}

/// Format flattened rows as human-readable text for LLM consumption.
pub fn format_rows_as_text(rows: &[Value]) -> String {
    if rows.is_empty() {
        return "No results found.".to_string();
    }

    let mut output = String::new();
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            output.push('\n');
        }
        if let Value::Object(map) = row {
            let pairs: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{k}: {}", format_value(v)))
                .collect();
            output.push_str(&pairs.join(", "));
        }
    }
    output
}

fn format_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flatten_single_batch() {
        let response = json!([
            {
                "results": [
                    { "campaign": { "id": "123", "name": "Test Campaign" } }
                ],
                "fieldMask": "campaign.id,campaign.name"
            }
        ]);
        let rows = flatten_search_response(&response).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["campaign.id"], json!("123"));
        assert_eq!(rows[0]["campaign.name"], json!("Test Campaign"));
    }

    #[test]
    fn flatten_multiple_batches() {
        let response = json!([
            {
                "results": [
                    { "campaign": { "id": "1" } }
                ],
                "fieldMask": "campaign.id"
            },
            {
                "results": [
                    { "campaign": { "id": "2" } },
                    { "campaign": { "id": "3" } }
                ],
                "fieldMask": "campaign.id"
            }
        ]);
        let rows = flatten_search_response(&response).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["campaign.id"], json!("1"));
        assert_eq!(rows[1]["campaign.id"], json!("2"));
        assert_eq!(rows[2]["campaign.id"], json!("3"));
    }

    #[test]
    fn flatten_empty_results() {
        let response = json!([
            {
                "results": [],
                "fieldMask": "campaign.id"
            }
        ]);
        let rows = flatten_search_response(&response).unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn flatten_no_results_key() {
        let response = json!([
            {
                "fieldMask": "campaign.id"
            }
        ]);
        let rows = flatten_search_response(&response).unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn not_array_error() {
        let response = json!({ "error": "bad" });
        let err = flatten_search_response(&response).unwrap_err();
        assert!(err.to_string().contains("not an array"));
    }

    #[test]
    fn resolve_nested_path() {
        let row = json!({ "campaign": { "name": "Hello" } });
        assert_eq!(resolve_path(&row, "campaign.name"), json!("Hello"));
    }

    #[test]
    fn resolve_missing_path() {
        let row = json!({ "campaign": { "name": "Hello" } });
        assert_eq!(resolve_path(&row, "campaign.missing"), Value::Null);
    }

    #[test]
    fn resolve_deeply_nested() {
        let row = json!({ "ad_group": { "criterion": { "keyword": { "text": "buy" } } } });
        assert_eq!(
            resolve_path(&row, "ad_group.criterion.keyword.text"),
            json!("buy")
        );
    }

    #[test]
    fn format_text_basic() {
        let rows = vec![
            json!({"campaign.id": "123", "campaign.name": "Test"}),
            json!({"campaign.id": "456", "campaign.name": "Other"}),
        ];
        let text = format_rows_as_text(&rows);
        assert!(text.contains("campaign.id: 123"));
        assert!(text.contains("campaign.name: Test"));
        assert!(text.contains("campaign.id: 456"));
        assert!(text.contains('\n'));
    }

    #[test]
    fn format_text_empty() {
        let rows: Vec<Value> = vec![];
        assert_eq!(format_rows_as_text(&rows), "No results found.");
    }

    #[test]
    fn format_value_types() {
        assert_eq!(format_value(&json!("hello")), "hello");
        assert_eq!(format_value(&json!(42)), "42");
        assert_eq!(format_value(&json!(true)), "true");
        assert_eq!(format_value(&Value::Null), "null");
        assert_eq!(format_value(&json!({"a": 1})), r#"{"a":1}"#);
    }

    #[test]
    fn flatten_keyword_ideas_parses_metrics() {
        let response = json!({
            "results": [
                {
                    "text": "ai video generator",
                    "keywordIdeaMetrics": {
                        "avgMonthlySearches": "1000",
                        "competition": "LOW",
                        "competitionIndex": "25",
                        "lowTopOfPageBidMicros": "100000",
                        "highTopOfPageBidMicros": "500000"
                    }
                }
            ]
        });
        let rows = flatten_keyword_ideas(&response);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["text"], json!("ai video generator"));
        assert_eq!(rows[0]["avg_monthly_searches"], json!(1000));
        assert_eq!(rows[0]["competition"], json!("LOW"));
        assert_eq!(rows[0]["competition_index"], json!(25));
        assert_eq!(rows[0]["low_top_of_page_bid_micros"], json!(100000));
        assert_eq!(rows[0]["high_top_of_page_bid_micros"], json!(500000));
    }

    #[test]
    fn flatten_keyword_ideas_handles_missing_metrics() {
        let response = json!({
            "results": [
                { "text": "no metrics" }
            ]
        });
        let rows = flatten_keyword_ideas(&response);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["text"], json!("no metrics"));
        assert_eq!(rows[0]["avg_monthly_searches"], Value::Null);
        assert_eq!(rows[0]["competition"], Value::Null);
    }

    #[test]
    fn flatten_keyword_ideas_no_results_key() {
        let response = json!({ "nextPageToken": "abc" });
        assert!(flatten_keyword_ideas(&response).is_empty());
    }

    #[test]
    fn sort_keyword_ideas_descending_nulls_last() {
        let mut rows = vec![
            json!({ "text": "low", "avg_monthly_searches": 10 }),
            json!({ "text": "none", "avg_monthly_searches": Value::Null }),
            json!({ "text": "high", "avg_monthly_searches": 1000 }),
            json!({ "text": "mid", "avg_monthly_searches": 100 }),
        ];
        sort_by_avg_monthly_searches_desc(&mut rows);
        let order: Vec<&str> = rows.iter().map(|r| r["text"].as_str().unwrap()).collect();
        assert_eq!(order, vec!["high", "mid", "low", "none"]);
    }
}

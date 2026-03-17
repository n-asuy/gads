use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::Deserialize;
use tokio::sync::Mutex;

use crate::error::GoogleAdsError;

const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub const ADS_SCOPE: &str = "https://www.googleapis.com/auth/adwords";

#[derive(Clone)]
pub struct AuthProvider {
    client_id: String,
    client_secret: String,
    refresh_token: String,
    http: Client,
    cache: Arc<Mutex<Option<CachedToken>>>,
}

struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

impl AuthProvider {
    pub fn new(client_id: String, client_secret: String, refresh_token: String) -> Self {
        Self {
            client_id,
            client_secret,
            refresh_token,
            http: Client::new(),
            cache: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn token(&self) -> Result<String, GoogleAdsError> {
        {
            let cache = self.cache.lock().await;
            if let Some(ref cached) = *cache {
                if cached.expires_at > Instant::now() {
                    return Ok(cached.access_token.clone());
                }
            }
        }

        let resp = self
            .http
            .post(TOKEN_ENDPOINT)
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("refresh_token", self.refresh_token.as_str()),
            ])
            .send()
            .await
            .map_err(|e| GoogleAdsError::Auth(format!("token request failed: {e}")))?;

        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(GoogleAdsError::Auth(format!(
                "token refresh failed: {body}"
            )));
        }

        let token_resp: TokenResponse = resp
            .json()
            .await
            .map_err(|e| GoogleAdsError::Auth(format!("invalid token response: {e}")))?;

        let expires_at =
            Instant::now() + Duration::from_secs(token_resp.expires_in.saturating_sub(60));
        let access_token = token_resp.access_token.clone();

        {
            let mut cache = self.cache.lock().await;
            *cache = Some(CachedToken {
                access_token: token_resp.access_token,
                expires_at,
            });
        }

        Ok(access_token)
    }
}

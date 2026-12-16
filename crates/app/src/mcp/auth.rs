//! Bearer-token authentication for `/mcp`, via mcp-authorization's OAuth layer.
//!
//! pray.rs is its own authorization server (`oauth_server`), so its access
//! tokens are opaque and live in the database — as do `prs_…` API keys. The
//! layer validates both through [`PrayTokens`] and inserts the caller's
//! capabilities (`AuthContext`) and [`McpUser`] into the request. Requests
//! without a token pass through anonymously; the handler then falls back to the
//! browser session, or to public read.

use mcp_authorization::oauth::{
    BoxFuture, MetadataService, OAuthConfig, TokenError, TokenVerifier, Verified,
};
use mcp_authorization::Capability;
use sqlx::SqlitePool;
use thanksgivings_core::UserId;
use thanksgivings_db::repository::{api_keys, groups, oauth};

use super::capabilities::*;

/// The user a verified bearer token belongs to, as inserted into the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct McpUser(pub UserId);

fn base_url() -> String {
    std::env::var("BASE_URL").unwrap_or_else(|_| "https://pray.rs".to_string())
}

/// Where `/mcp`'s protected resource metadata is served (and what every
/// `WWW-Authenticate` challenge points at).
pub fn resource_metadata_url() -> String {
    format!("{}/.well-known/oauth-protected-resource", base_url())
}

/// The OAuth configuration for `/mcp`: tokens we issued ourselves, anonymous
/// access allowed (public read needs no login), metadata at the URL clients
/// already know.
pub fn oauth_config(pool: SqlitePool) -> OAuthConfig {
    let base = base_url();
    OAuthConfig::with_verifier(&base, format!("{base}/mcp"), PrayTokens(pool))
        .metadata_url(resource_metadata_url())
        .scopes_supported(["mcp"])
        .allow_anonymous(true)
}

/// RFC 9728 protected resource metadata for `/mcp`.
pub fn metadata_service(config: &OAuthConfig) -> MetadataService {
    MetadataService::new(config)
}

/// The capabilities a signed-in user holds.
pub async fn capability_names(user_id: UserId, pool: &SqlitePool) -> Vec<&'static str> {
    let has_groups = groups::list_for_user(pool, user_id)
        .await
        .map(|g| !g.is_empty())
        .unwrap_or(false);
    let mut caps = vec![ReadPublic::NAME, ReadOwn::NAME, WriteOwn::NAME, ManageGroups::NAME, Pray::NAME];
    if has_groups {
        caps.push(ReadGroup::NAME);
        caps.push(ShareToGroup::NAME);
    }
    caps
}

/// Resolves a bearer token: a static API key, else an OAuth access token.
pub struct PrayTokens(pub SqlitePool);

impl TokenVerifier for PrayTokens {
    fn verify<'a>(&'a self, token: &'a str) -> BoxFuture<'a, Result<Verified, TokenError>> {
        Box::pin(async move {
            let pool = &self.0;
            let unavailable = |e: sqlx::Error| TokenError::Unavailable(e.to_string());
            let user = match api_keys::authenticate(pool, token).await.map_err(unavailable)? {
                Some(user) => user,
                None => oauth::authenticate(pool, token)
                    .await
                    .map_err(unavailable)?
                    .ok_or_else(|| TokenError::invalid_because("unknown, expired or revoked token"))?,
            };
            Ok(Verified::new(capability_names(user, pool).await)
                .with_scopes(["mcp"])
                .with_extension(McpUser(user)))
        })
    }
}

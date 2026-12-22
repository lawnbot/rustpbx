//! Desk-phone provisioning (Yealink, Snom, Grandstream, Fanvil).
//!
//! A phone fetches `<path>/<vendor>/<file>` (found via DHCP option 66) and
//! gets its SIP accounts, BLF keys, phonebook URL and feature-key sync.
//!
//! ## Access control
//!
//! The configuration contains SIP passwords, so:
//! * Only clients inside `allowed_ips` are served (LAN only; an empty list
//!   refuses everyone).
//! * Only MACs assigned in the console are served; others get 404.
//! * While the setup window is open (console: "allow setup") and the device
//!   has no password yet, it may fetch without credentials. That delivery
//!   sets a fresh per-device provisioning password on the phone; the window
//!   closes on the first fetch authenticated with it. Afterwards every
//!   fetch needs it (HTTP Basic, user = MAC). "Allow setup" clears the
//!   password, so a reset phone can set up again.
//! * Wrong passwords feed `[security.bans]`; banned sources get 403.

#[cfg(feature = "console")]
use crate::addons::SidebarItem;
use crate::addons::{Addon, AddonCategory, AuthAttempt, AuthAttemptOutcome};
use crate::app::AppState;
use crate::handler::middleware::clientaddr::ClientAddr;
use async_trait::async_trait;
use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use ipnet::IpNet;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::sync::Arc;

pub mod config;
#[cfg(feature = "console")]
mod console;
pub mod models;
pub mod vendor_settings;
pub mod vendors;

pub use config::ProvisioningConfig;
use vendors::{BlfKey, FileRequest, KeyData, KeyKind, LineData, PhonebookData, RenderData, Vendor};

pub const ADDON_ID: &str = "provisioning";
const AUTH_METHOD: &str = "PROVISIONING";

pub struct ProvisioningAddon;

impl Default for ProvisioningAddon {
    fn default() -> Self {
        Self::new()
    }
}

impl ProvisioningAddon {
    pub fn new() -> Self {
        Self
    }
}

pub(crate) struct Ctx {
    pub state: AppState,
    pub config: ProvisioningConfig,
    networks: Vec<IpNet>,
}

impl Ctx {
    /// Context outside the fetch route (console preview).
    #[cfg(feature = "console")]
    pub(crate) fn for_state(state: AppState) -> Self {
        let config = load_config(&state);
        let networks = config.networks().0;
        Self {
            state,
            config,
            networks,
        }
    }
}

/// Where a configuration is served from: the host the phone used and
/// whether it came over HTTPS.
pub(crate) struct Origin {
    pub host: String,
    pub port: Option<u16>,
    pub secure: bool,
}

/// Most keys a device's own layout may hold.
pub(crate) const KEYS_MAX: usize = 64;

/// What a `check-sync` NOTIFY asks of a phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneAction {
    /// Fetch the configuration again without restarting.
    Resync,
    /// Restart (fetches the configuration and renews its subscriptions).
    Reboot,
}

impl PhoneAction {
    fn event(self) -> &'static str {
        match self {
            Self::Resync => "check-sync;reboot=false",
            Self::Reboot => "check-sync;reboot=true",
        }
    }
}

/// How a phone answered a `check-sync` NOTIFY.
#[derive(Debug, PartialEq, Eq)]
pub enum NotifyOutcome {
    /// The phone accepted it (2xx).
    Accepted,
    /// The phone refused it, e.g. 489 or 403 when it ignores check-sync.
    Refused(u16),
    /// No registration of the extension.
    NotRegistered,
    /// No final answer within five seconds.
    NoAnswer,
}

/// Send `Event: check-sync` to the phone registered as `extension`, the way
/// the PBX reaches it for a call. How a phone reacts is its own setting
/// (Yealink: `sip.notify_reboot_enable`).
pub async fn notify_phone(
    server: &crate::proxy::server::SipServerInner,
    extension: &str,
    action: PhoneAction,
) -> anyhow::Result<NotifyOutcome> {
    let Some(location) = crate::call::sip::resolve_agent_registration(server, extension).await
    else {
        return Ok(NotifyOutcome::NotRegistered);
    };
    let caller = location
        .registered_aor
        .clone()
        .unwrap_or_else(|| location.aor.clone());
    let contact = server
        .contact_uri_for_location(&location)
        .ok_or_else(|| anyhow::anyhow!("no SIP Contact for the check-sync NOTIFY"))?;
    let target = Box::new(rsipstack::dialog::invitation::InviteOption {
        callee: location.aor.clone(),
        caller,
        contact,
        destination: location.destination.clone(),
        ..Default::default()
    });
    let sent = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::call::sip::send_event_notify(
            &server.dialog_layer,
            server.endpoint.inner.clone(),
            target,
            action.event(),
        ),
    )
    .await;
    Ok(match sent {
        Ok(Ok(Some(response))) if response.status_code.code() < 300 => NotifyOutcome::Accepted,
        Ok(Ok(Some(response))) => NotifyOutcome::Refused(response.status_code.code()),
        Ok(Ok(None)) | Err(_) => NotifyOutcome::NoAnswer,
        Ok(Err(e)) => return Err(e),
    })
}

/// The address a device is registered from as `extension`. Unlike the address
/// of the last configuration fetch it follows an address change at once.
/// `None` = no phone of this vendor is registered.
pub async fn registered_ip(
    server: &crate::proxy::server::SipServerInner,
    extension: &str,
    vendor: Vendor,
    fetch_user_agent: Option<&str>,
) -> Option<String> {
    let realm = server.proxy_config.load().select_realm("");
    for host in [realm.as_str(), "localhost"] {
        let uri = crate::call::build_sip_uri(extension, host);
        let Ok(uri) = uri.parse::<rsipstack::sip::Uri>() else {
            continue;
        };
        let locations = server.locator.lookup(&uri).await.unwrap_or_default();
        if let Some(ip) = device_ip(&locations, vendor, fetch_user_agent) {
            return Some(ip);
        }
    }
    None
}

/// The device's address among the registrations of its extension, which may
/// include softphones: only a User-Agent naming the vendor counts. The one the
/// device fetches its configuration with wins (Yealink appends the MAC there),
/// then the latest registration.
pub(crate) fn device_ip(
    locations: &[crate::call::Location],
    vendor: Vendor,
    fetch_user_agent: Option<&str>,
) -> Option<String> {
    locations
        .iter()
        .filter_map(|location| {
            let agent = location.user_agent.as_deref()?.trim();
            if !agent.to_ascii_lowercase().contains(vendor.id()) {
                return None;
            }
            let same = fetch_user_agent.is_some_and(|fetch| fetch.starts_with(agent));
            let ip = location.destination.as_ref()?.addr.host.to_string();
            Some(((same, location.last_modified), ip))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, ip)| ip)
}

/// Whether the PBX accepts feature-key sync (`[proxy.feature_codes]
/// key_sync`). Read through serde so this addon does not depend on the
/// feature-codes module; a build or config without it counts as off.
fn pbx_key_sync(proxy: &crate::config::ProxyConfig) -> bool {
    serde_json::to_value(proxy).is_ok_and(|value| key_sync_in(&value))
}

/// `[proxy] pickup_prefix` (directed call pickup), read the same way.
fn pbx_pickup_prefix(proxy: &crate::config::ProxyConfig) -> Option<String> {
    serde_json::to_value(proxy)
        .ok()
        .and_then(|value| pickup_prefix_in(&value))
}

/// `pickup_prefix` of a serialized `[proxy]` section.
pub(crate) fn pickup_prefix_in(proxy: &serde_json::Value) -> Option<String> {
    proxy
        .get("pickup_prefix")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// `feature_codes.key_sync` of a serialized `[proxy]` section.
pub(crate) fn key_sync_in(proxy: &serde_json::Value) -> bool {
    proxy
        .pointer("/feature_codes/key_sync")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

pub(crate) fn load_config(state: &AppState) -> ProvisioningConfig {
    ProvisioningConfig::from_toml(state.addon_config(ADDON_ID)).unwrap_or_else(|e| {
        tracing::error!(error = %e, "invalid [addons.provisioning]; using defaults");
        ProvisioningConfig::default()
    })
}

#[async_trait]
impl Addon for ProvisioningAddon {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn id(&self) -> &'static str {
        ADDON_ID
    }

    fn name(&self) -> &'static str {
        "Provisioning"
    }

    fn description(&self) -> &'static str {
        "Zero-touch configuration of desk phones: SIP accounts, BLF keys, phonebook and feature-key sync."
    }

    fn category(&self) -> AddonCategory {
        AddonCategory::Community
    }

    async fn initialize(&self, _state: AppState) -> anyhow::Result<()> {
        Ok(())
    }

    fn migrations(&self) -> Vec<Box<dyn sea_orm_migration::MigrationTrait>> {
        vec![
            Box::new(models::Migration),
            Box::new(models::KeyLayoutMigration),
            Box::new(vendor_settings::Migration),
        ]
    }

    fn locales_dir(&self) -> Option<String> {
        Some(crate::addons::addon_locales_dir(ADDON_ID))
    }

    fn router(&self, state: AppState) -> Option<Router> {
        let config = load_config(&state);
        let (networks, invalid) = config.networks();
        for entry in &invalid {
            tracing::warn!(entry, "provisioning: ignoring invalid allowed_ips entry");
        }
        if networks.is_empty() {
            tracing::warn!("provisioning: allowed_ips is empty, every phone request is refused");
        }
        let base = config.base_path();
        let ctx = Arc::new(Ctx {
            state,
            config,
            networks,
        });
        Some(
            Router::new()
                .route(&format!("{base}/{{vendor}}/{{*file}}"), get(fetch_handler))
                .with_state(ctx),
        )
    }

    #[cfg(feature = "console")]
    fn console_page_routes(
        &self,
        _state: &crate::console::ConsoleState,
    ) -> Option<Router<Arc<crate::console::ConsoleState>>> {
        Some(console::page_urls())
    }

    #[cfg(feature = "console")]
    fn console_api_routes(
        &self,
        _state: &crate::console::ConsoleState,
    ) -> Option<Router<Arc<crate::console::ConsoleState>>> {
        Some(console::api_urls())
    }

    #[cfg(feature = "console")]
    fn sidebar_items(&self, state: AppState) -> Vec<SidebarItem> {
        let base_path = state
            .console
            .as_ref()
            .map(|c| c.base_path().to_string())
            .unwrap_or_else(|| "/console".to_string());
        vec![SidebarItem {
            name: "Provisioning".to_string(),
            name_key: Some("provisioning.sidebar_name".to_string()),
            icon: r#"<svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="size-5"><path stroke-linecap="round" stroke-linejoin="round" d="M10.5 1.5H8.25A2.25 2.25 0 0 0 6 3.75v16.5a2.25 2.25 0 0 0 2.25 2.25h7.5A2.25 2.25 0 0 0 18 20.25V3.75a2.25 2.25 0 0 0-2.25-2.25H13.5m-3 0V3h3V1.5m-3 0h3m-3 18.75h3" /></svg>"#.to_string(),
            url: format!("{base_path}/provisioning"),
            permission: None,
        }]
    }
}

fn plain(status: StatusCode) -> Response {
    status.into_response()
}

fn challenge() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"Provisioning\", charset=\"UTF-8\""),
        )],
    )
        .into_response()
}

pub(crate) fn hash_secret(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// A fresh per-device password (two v4 UUIDs, 64 random hex digits).
fn new_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = u8::from(a.len() != b.len());
    for (i, x) in a.iter().enumerate() {
        diff |= x ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    use base64::Engine as _;
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (user, pass) = decoded.split_once(':')?;
    Some((user.to_string(), pass.to_string()))
}

/// Outcome of the access check for a known device.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    /// Authenticated with the device password.
    Serve,
    /// Setup window open and no password issued yet: deliver one.
    Setup,
    /// A password exists: ask for it (phones retry after a 401).
    Challenge,
    /// Wrong password: count the failure, then challenge.
    Fail,
    /// Never set up and no window open.
    Closed,
}

/// Re-opening the window clears the device password (console), so a reset
/// phone gets a fresh one. While a password exists, anonymous requests are
/// only challenged: a phone first asks without credentials, and serving
/// those would rotate its password on every fetch.
fn decide(authenticated: bool, presented: bool, has_secret: bool, armed: bool) -> Decision {
    match (authenticated, presented, has_secret, armed) {
        (true, ..) => Decision::Serve,
        (false, _, false, true) => Decision::Setup,
        (false, true, true, _) => Decision::Fail,
        (false, false, true, _) => Decision::Challenge,
        (false, _, false, false) => Decision::Closed,
    }
}

/// How the request may be served.
#[derive(Debug, PartialEq, Eq)]
enum Grant {
    /// Authenticated with the device password.
    Authenticated,
    /// Setup window open: deliver with this new device password.
    Setup(String),
}

async fn fetch_handler(
    State(ctx): State<Arc<Ctx>>,
    client: ClientAddr,
    Path((vendor, file)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let ip = client.ip();
    let bans = ctx.state.sip_server().inner.bans.clone();
    if bans.as_ref().is_some_and(|b| b.is_banned(&ip)) {
        tracing::warn!(%ip, "provisioning request from banned source");
        return plain(StatusCode::FORBIDDEN);
    }
    if !ctx.networks.iter().any(|n| n.contains(&ip)) {
        tracing::warn!(%ip, "provisioning request outside allowed_ips");
        return plain(StatusCode::FORBIDDEN);
    }
    if ctx.config.require_tls && !client.is_secure {
        return (StatusCode::FORBIDDEN, "HTTPS required").into_response();
    }
    let Some(vendor) = Vendor::from_id(&vendor) else {
        return plain(StatusCode::NOT_FOUND);
    };
    let (mac, boot) = match vendors::parse_file(vendor, &file) {
        Some(FileRequest::Device(mac)) => (mac, false),
        Some(FileRequest::Boot(mac)) => (mac, true),
        Some(FileRequest::Common) => {
            return config_response(vendor, vendors::render_common(vendor));
        }
        None => return plain(StatusCode::NOT_FOUND),
    };
    let db = ctx.state.db();
    let device = match models::Entity::find()
        .filter(models::Column::Mac.eq(&mac))
        .one(db)
        .await
    {
        Ok(Some(device)) if device.vendor == vendor.id() => device,
        Ok(_) => {
            tracing::info!(%ip, mac, vendor = vendor.id(), "provisioning: unknown device");
            return plain(StatusCode::NOT_FOUND);
        }
        Err(e) => {
            tracing::error!(error = %e, "provisioning: device lookup failed");
            return plain(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    if boot {
        let Some((host, port)) = request_host(&headers) else {
            return plain(StatusCode::BAD_REQUEST);
        };
        let url = provisioning_url(&ctx.config, vendor, client.is_secure, &host, port);
        return config_response(vendor, vendors::render_yealink_boot(&url, &mac));
    }

    let now = chrono::Utc::now();
    let presented = basic_credentials(&headers);
    let authenticated = match (&presented, &device.secret_hash) {
        (Some((user, pass)), Some(hash)) => {
            vendors::normalize_mac(user).as_deref() == Some(mac.as_str())
                && constant_time_eq(hash_secret(pass).as_bytes(), hash.as_bytes())
        }
        _ => false,
    };
    let grant = match decide(
        authenticated,
        presented.is_some(),
        device.secret_hash.is_some(),
        device.is_armed(now),
    ) {
        Decision::Serve => Grant::Authenticated,
        Decision::Setup => Grant::Setup(new_secret()),
        Decision::Challenge => return challenge(),
        Decision::Fail => {
            report_failure(&ctx.state, bans.as_deref(), ip, &mac).await;
            return challenge();
        }
        Decision::Closed => {
            tracing::info!(%ip, mac, "provisioning: setup window closed");
            return plain(StatusCode::FORBIDDEN);
        }
    };

    let credentials = match &grant {
        Grant::Setup(secret) => Some((mac.clone(), secret.clone())),
        Grant::Authenticated => None,
    };
    let Some((host, port)) = request_host(&headers) else {
        return plain(StatusCode::BAD_REQUEST);
    };
    let origin = Origin {
        host,
        port,
        secure: client.is_secure,
    };
    let body = match render_device(&ctx, &device, vendor, &origin, credentials).await {
        Ok(rendered) => rendered.body,
        Err(e) => {
            tracing::error!(error = %e, mac, "provisioning: building the configuration failed");
            return plain(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let mut active: models::ActiveModel = device.clone().into();
    match &grant {
        Grant::Setup(secret) => {
            active.secret_hash = Set(Some(hash_secret(secret)));
            tracing::info!(%ip, mac, "provisioning: setup delivery, device password issued");
        }
        Grant::Authenticated => {
            if device.armed_until.is_some() {
                active.armed_until = Set(None);
                tracing::info!(%ip, mac, "provisioning: device set up, window closed");
            }
        }
    }
    if matches!(grant, Grant::Authenticated) {
        ctx.state
            .addon_registry
            .dispatch_auth_attempt(&AuthAttempt {
                username: mac.clone(),
                realm: None,
                method: AUTH_METHOD.to_string(),
                source: Some(ip.to_string()),
                outcome: AuthAttemptOutcome::Success,
            });
    }
    active.last_fetch_at = Set(Some(now));
    active.last_ip = Set(Some(ip.to_string()));
    active.last_user_agent = Set(headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|ua| ua.chars().take(255).collect()));
    active.updated_at = Set(now);
    if let Err(e) = active.update(db).await {
        // Never hand out a password that was not stored.
        tracing::error!(error = %e, mac, "provisioning: storing the fetch failed");
        return plain(StatusCode::INTERNAL_SERVER_ERROR);
    }
    config_response(vendor, body)
}

fn config_response(vendor: Vendor, body: String) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(vendor.content_type()),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response()
}

async fn report_failure(
    state: &AppState,
    bans: Option<&crate::security::BanStore>,
    ip: IpAddr,
    mac: &str,
) {
    tracing::warn!(%ip, mac, "provisioning authentication failed");
    state.addon_registry.dispatch_auth_attempt(&AuthAttempt {
        username: mac.to_string(),
        realm: None,
        method: AUTH_METHOD.to_string(),
        source: Some(ip.to_string()),
        outcome: AuthAttemptOutcome::BadCredentials,
    });
    if let Some(bans) = bans {
        bans.record_auth_failure(ip, mac, AUTH_METHOD).await;
    }
}

pub(crate) fn request_host(headers: &HeaderMap) -> Option<(String, Option<u16>)> {
    let host = headers.get(header::HOST)?.to_str().ok()?.trim();
    if host.is_empty() {
        return None;
    }
    if let Some(rest) = host.strip_prefix('[') {
        let (ip, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':').and_then(|p| p.parse().ok());
        return Some((format!("[{ip}]"), port));
    }
    match host.rsplit_once(':') {
        Some((h, p)) => Some((h.to_string(), p.parse().ok())),
        None => Some((host.to_string(), None)),
    }
}

/// Base URL for later fetches, ending with `/`.
fn provisioning_url(
    cfg: &ProvisioningConfig,
    vendor: Vendor,
    secure: bool,
    req_host: &str,
    req_port: Option<u16>,
) -> String {
    match &cfg.provisioning_url {
        Some(url) => format!("{}/{}/", url.trim_end_matches('/'), vendor.id()),
        None => {
            let scheme = if secure { "https" } else { "http" };
            let host = match req_port {
                Some(port) => format!("{req_host}:{port}"),
                None => req_host.to_string(),
            };
            format!("{scheme}://{host}{}/{}/", cfg.base_path(), vendor.id())
        }
    }
}

/// A device's configuration and what went wrong with its custom settings.
pub(crate) struct Rendered {
    pub body: String,
    /// Custom settings that failed to render and were left out.
    pub custom_errors: Vec<String>,
}

/// The configuration of `device`: the built-in template (or the
/// `<vendor>.j2` override), then the vendor's and the device's custom
/// settings. A custom template that fails to render is left out and
/// logged, so a typo does not take a phone's whole configuration away.
pub(crate) async fn render_device(
    ctx: &Ctx,
    device: &models::Model,
    vendor: Vendor,
    origin: &Origin,
    credentials: Option<(String, String)>,
) -> anyhow::Result<Rendered> {
    let data = build_render_data(ctx, device, vendor, origin, credentials).await?;
    render_data(ctx, device, &data).await
}

pub(crate) async fn render_data(
    ctx: &Ctx,
    device: &models::Model,
    data: &RenderData,
) -> anyhow::Result<Rendered> {
    let mut body = render_with_override(&ctx.config, data)?;
    let mut custom_errors = Vec::new();
    let vendor_settings = vendor_settings::Entity::find_by_id(data.vendor.id().to_string())
        .one(ctx.state.db())
        .await?
        .map(|row| row.custom_settings);
    for (scope, template) in [
        ("vendor", vendor_settings),
        ("device", device.custom_settings.clone()),
    ] {
        let Some(template) = template.filter(|t| !t.trim().is_empty()) else {
            continue;
        };
        match vendors::render_custom(data.vendor, &template, data) {
            Ok(custom) => body = vendors::apply_custom(data.vendor, body, &custom),
            Err(error) => {
                tracing::warn!(mac = device.mac, scope, %error, "provisioning: custom settings left out");
                custom_errors.push(format!("{scope}: {error}"));
            }
        }
    }
    Ok(Rendered {
        body,
        custom_errors,
    })
}

pub(crate) async fn build_render_data(
    ctx: &Ctx,
    device: &models::Model,
    vendor: Vendor,
    origin: &Origin,
    credentials: Option<(String, String)>,
) -> anyhow::Result<RenderData> {
    use crate::models::extension;
    let db = ctx.state.db();
    let cfg = &ctx.config;
    let (req_host, req_port) = (origin.host.clone(), origin.port);

    let mut lines = Vec::new();
    for (i, id) in device
        .line_ids()
        .into_iter()
        .take(vendor.max_lines())
        .enumerate()
    {
        let Some(ext) = extension::Entity::find_by_id(id).one(db).await? else {
            continue;
        };
        if ext.login_disabled {
            continue;
        }
        // The user backend decrypts the stored SIP password (fail-closed).
        let password = ctx
            .state
            .sip_server()
            .inner
            .user_backend
            .get_user(&ext.extension, None, None)
            .await
            .map_err(|e| anyhow::anyhow!("user lookup for {} failed: {e}", ext.extension))?
            .and_then(|u| u.password)
            .unwrap_or_default();
        if password.is_empty() {
            tracing::warn!(
                mac = device.mac,
                extension = ext.extension,
                "provisioning: extension has no SIP password; any device can register as it and the phonebook refuses it"
            );
        }
        lines.push(LineData {
            index: i + 1,
            display_name: ext
                .display_name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| ext.extension.clone()),
            extension: ext.extension,
            password,
        });
    }

    let keys = device_keys(ctx, device, lines.first().map(|l| l.extension.as_str())).await?;
    let blf = keys
        .iter()
        .filter(|key| key.kind == KeyKind::Blf)
        .map(|key| BlfKey {
            number: key.value.clone(),
            label: key.label.clone(),
        })
        .collect();

    let proxy = ctx.state.config().proxy.clone();
    let sip_host = cfg.sip_server.clone().unwrap_or_else(|| req_host.clone());
    let sip_port = cfg.sip_port.or(proxy.udp_port).unwrap_or(5060);
    let provisioning_url = provisioning_url(cfg, vendor, origin.secure, &req_host, req_port);
    let phonebook = match (&cfg.phonebook_url, lines.first()) {
        (Some(url), Some(line)) => Some(PhonebookData {
            url: url.replace("{vendor}", vendor.id()),
            name: cfg.phonebook_name.clone(),
            user: line.extension.clone(),
            password: line.password.clone(),
        }),
        _ => None,
    };
    let (provisioning_user, provisioning_password) = match credentials {
        Some((user, pass)) => (Some(user), Some(pass)),
        None => (None, None),
    };
    Ok(RenderData {
        vendor,
        mac: device.mac.clone(),
        lines,
        sip_host,
        sip_port,
        transport: cfg.transport.to_ascii_lowercase(),
        provisioning_url,
        provisioning_user,
        provisioning_password,
        phonebook,
        feature_key_sync: cfg.feature_key_sync.unwrap_or_else(|| pbx_key_sync(&proxy)),
        pickup_code: cfg
            .pickup_code
            .clone()
            .or_else(|| pbx_pickup_prefix(&proxy))
            .map(|code| code.trim().to_string())
            .filter(|code| !code.is_empty()),
        blf_transfer: cfg.blf_transfer,
        resync_interval_mins: cfg.resync_interval_mins,
        protect_local_settings: cfg.protect_local_settings,
        blf,
        keys,
        time_zone: cfg.time_zone.clone(),
        time_zone_name: cfg.time_zone_name.clone(),
        ntp_server: cfg.ntp_server.clone(),
        language: cfg.language.clone(),
    })
}

/// Programmable keys: the device's own layout, else BLF keys for the
/// colleagues of the first line's departments (when enabled).
async fn device_keys(
    ctx: &Ctx,
    device: &models::Model,
    own: Option<&str>,
) -> anyhow::Result<Vec<KeyData>> {
    use crate::models::{extension, extension_department};
    let db = ctx.state.db();
    let max = ctx.config.blf_max;
    let label = |ext: &extension::Model| {
        ext.display_name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| ext.extension.clone())
    };
    if let Some(specs) = device.keys() {
        let mut keys = Vec::new();
        for spec in specs.into_iter().take(KEYS_MAX) {
            let own_label = spec.label.trim().to_string();
            let label = match spec.kind {
                _ if !own_label.is_empty() => own_label,
                KeyKind::Blf => extension::Entity::find()
                    .filter(extension::Column::Extension.eq(&spec.value))
                    .one(db)
                    .await?
                    .as_ref()
                    .map(label)
                    .unwrap_or_else(|| spec.value.clone()),
                KeyKind::SpeedDial => spec.value.clone(),
                KeyKind::Dnd => "DND".to_string(),
                KeyKind::None => String::new(),
            };
            keys.push(KeyData {
                kind: spec.kind,
                value: spec.value,
                label,
            });
        }
        return Ok(keys);
    }
    let (true, Some(own)) = (ctx.config.blf_auto_department, own) else {
        return Ok(Vec::new());
    };
    let Some(me) = extension::Entity::find()
        .filter(extension::Column::Extension.eq(own))
        .one(db)
        .await?
    else {
        return Ok(Vec::new());
    };
    let departments: Vec<i64> = extension_department::Entity::find()
        .filter(extension_department::Column::ExtensionId.eq(me.id))
        .all(db)
        .await?
        .into_iter()
        .map(|row| row.department_id)
        .collect();
    if departments.is_empty() {
        return Ok(Vec::new());
    }
    let colleague_ids: Vec<i64> = extension_department::Entity::find()
        .filter(extension_department::Column::DepartmentId.is_in(departments))
        .filter(extension_department::Column::ExtensionId.ne(me.id))
        .all(db)
        .await?
        .into_iter()
        .map(|row| row.extension_id)
        .collect();
    let mut colleagues = extension::Entity::find()
        .filter(extension::Column::Id.is_in(colleague_ids))
        .filter(extension::Column::LoginDisabled.eq(false))
        .all(db)
        .await?;
    colleagues.sort_by(|a, b| a.extension.cmp(&b.extension));
    colleagues.dedup_by_key(|e| e.id);
    Ok(colleagues
        .iter()
        .take(max)
        .map(|ext| KeyData {
            kind: KeyKind::Blf,
            value: ext.extension.clone(),
            label: label(ext),
        })
        .collect())
}

/// Render with `<template_dir>/<vendor>.j2` when present, else built-in.
fn render_with_override(cfg: &ProvisioningConfig, data: &RenderData) -> anyhow::Result<String> {
    let path = std::path::Path::new(&cfg.template_dir).join(format!("{}.j2", data.vendor.id()));
    if !path.is_file() {
        return Ok(vendors::render(data));
    }
    let source = std::fs::read_to_string(&path)?;
    let env = minijinja::Environment::new();
    Ok(env.render_str(&source, data)?)
}

#[cfg(test)]
mod tests;

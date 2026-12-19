//! Console page and JSON API for provisioned devices.
//!
//! Viewing needs `extensions:read`, changes need `extensions:write`: a
//! device assignment hands an extension's SIP password to a phone.

use super::models::{self, ActiveModel, Column, Entity, KeyKind, KeySpec};
use super::vendor_settings;
use super::vendors::{self, Vendor};
use crate::console::config_helpers::json_error;
use crate::console::{ConsoleState, middleware::AuthRequired};
use crate::models::extension;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn page_urls() -> Router<Arc<ConsoleState>> {
    Router::new().route("/provisioning", get(page_index))
}

pub fn api_urls() -> Router<Arc<ConsoleState>> {
    Router::new()
        .route(
            "/provisioning/devices",
            get(list_devices).put(create_device),
        )
        .route(
            "/provisioning/devices/{id}",
            patch(update_device).delete(delete_device),
        )
        .route("/provisioning/devices/{id}/arm", post(arm_device))
        .route("/provisioning/devices/{id}/disarm", post(disarm_device))
        .route("/provisioning/devices/{id}/notify", post(notify_device))
        .route("/provisioning/devices/{id}/preview", get(preview_device))
        .route("/provisioning/vendor-settings", get(list_vendor_settings))
        .route(
            "/provisioning/vendor-settings/{vendor}",
            put(save_vendor_settings),
        )
}

/// Largest custom-settings template accepted.
const CUSTOM_SETTINGS_MAX: usize = 16 * 1024;

fn settings(state: &ConsoleState) -> super::ProvisioningConfig {
    state
        .app_state()
        .map(|app| super::load_config(&app))
        .unwrap_or_default()
}

fn vendor_list() -> Vec<Value> {
    Vendor::ALL
        .iter()
        .map(|v| {
            json!({
                "id": v.id(),
                "max_lines": v.max_lines(),
                "tested": v.tested(),
            })
        })
        .collect()
}

async fn page_index(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    AuthRequired(user): AuthRequired,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "read").await {
        return resp;
    }
    let cfg = settings(&state);
    state.render_with_headers(
        "provisioning/provisioning_index.html",
        json!({
            "nav_active": "provisioning",
            "vendors": vendor_list(),
            "fetch_path": cfg.base_path(),
            "setup_window_mins": cfg.setup_window_mins,
            "acl_configured": !cfg.networks().0.is_empty(),
        }),
        &headers,
    )
}

fn device_json(device: &models::Model, now: chrono::DateTime<chrono::Utc>) -> Value {
    let mut value = serde_json::to_value(device).unwrap_or_else(|_| json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("armed".into(), json!(device.is_armed(now)));
        obj.insert("has_secret".into(), json!(device.secret_hash.is_some()));
        obj.insert("line_ids".into(), json!(device.line_ids()));
        obj.insert("blf_numbers".into(), json!(device.blf_numbers()));
        obj.insert("keys".into(), json!(device.keys()));
    }
    value
}

async fn list_devices(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "read").await {
        return resp;
    }
    let db = state.db();
    let devices = match Entity::find().order_by_asc(Column::Mac).all(db).await {
        Ok(d) => d,
        Err(e) => return server_error(e),
    };
    let extensions = match extension::Entity::find()
        .order_by_asc(extension::Column::Extension)
        .all(db)
        .await
    {
        Ok(e) => e,
        Err(e) => return server_error(e),
    };
    let now = chrono::Utc::now();
    let mut extension_list = Vec::with_capacity(extensions.len());
    for e in &extensions {
        extension_list.push(json!({
            "id": e.id,
            "extension": e.extension,
            "display_name": e.display_name,
            "login_disabled": e.login_disabled,
            "has_password": has_sip_password(&state, e).await,
        }));
    }
    let app = state.app_state();
    let mut device_list = Vec::with_capacity(devices.len());
    for device in &devices {
        let mut value = device_json(device, now);
        let line = device
            .line_ids()
            .first()
            .and_then(|id| extensions.iter().find(|e| e.id == *id));
        if let (Some(app), Some(line), Some(vendor)) = (&app, line, Vendor::from_id(&device.vendor))
        {
            value["registered_ip"] = json!(
                super::registered_ip(
                    &app.sip_server().inner,
                    &line.extension,
                    vendor,
                    device.last_user_agent.as_deref(),
                )
                .await
            );
        }
        device_list.push(value);
    }
    Json(json!({
        "devices": device_list,
        "extensions": extension_list,
        "vendors": vendor_list(),
    }))
    .into_response()
}

/// Whether the extension has a SIP password. The core accepts an empty
/// password for SIP, so such an extension is open to any device on the
/// network, and the phonebook addon refuses it. Asks the user backend, which
/// decrypts stored passwords; falls back to the raw column.
async fn has_sip_password(state: &ConsoleState, ext: &extension::Model) -> bool {
    let stored = ext.sip_password.as_deref().is_some_and(|p| !p.is_empty());
    let Some(app) = state.app_state() else {
        return stored;
    };
    match app
        .sip_server()
        .inner
        .user_backend
        .get_user(&ext.extension, None, None)
        .await
    {
        Ok(Some(user)) => user.password.as_deref().is_some_and(|p| !p.is_empty()),
        _ => stored,
    }
}

fn server_error(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "provisioning console request failed");
    json_error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

#[derive(Debug, Deserialize)]
pub(crate) struct DevicePayload {
    pub mac: Option<String>,
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub label: Option<String>,
    #[serde(default)]
    pub lines: Vec<i64>,
    /// BLF extensions; the older form of `keys`. `None` = automatic.
    pub blf: Option<Vec<String>>,
    /// The device's own key layout; `None` (and no `blf`) = automatic.
    pub keys: Option<Vec<KeySpec>>,
    /// Template added to the generated configuration.
    pub custom_settings: Option<String>,
}

/// A validated payload.
#[derive(Debug, PartialEq)]
pub(crate) struct DeviceInput {
    pub mac: String,
    pub vendor: Vendor,
    pub model: Option<String>,
    pub label: Option<String>,
    pub lines: Vec<i64>,
    pub keys: Option<Vec<KeySpec>>,
    pub custom_settings: Option<String>,
}

fn trimmed(value: &Option<String>, max: usize) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.chars().take(max).collect())
}

pub(crate) fn validate(payload: &DevicePayload) -> Result<DeviceInput, String> {
    let mac = payload
        .mac
        .as_deref()
        .and_then(vendors::normalize_mac)
        .ok_or("invalid MAC address")?;
    let vendor = payload
        .vendor
        .as_deref()
        .and_then(Vendor::from_id)
        .ok_or("unknown vendor")?;
    let mut lines = Vec::new();
    for id in &payload.lines {
        if !lines.contains(id) {
            lines.push(*id);
        }
    }
    if lines.is_empty() {
        return Err("at least one line is required".into());
    }
    if lines.len() > vendor.max_lines() {
        return Err(format!(
            "{} supports at most {} lines",
            vendor.id(),
            vendor.max_lines()
        ));
    }
    let keys = match (&payload.keys, &payload.blf) {
        (Some(keys), _) => Some(validate_keys(keys)?),
        (None, Some(numbers)) => Some(validate_keys(
            &numbers
                .iter()
                .filter(|n| !n.trim().is_empty())
                .map(|n| KeySpec {
                    kind: KeyKind::Blf,
                    value: n.clone(),
                    label: String::new(),
                })
                .collect::<Vec<_>>(),
        )?),
        (None, None) => None,
    };
    Ok(DeviceInput {
        mac,
        vendor,
        model: trimmed(&payload.model, 64),
        label: trimmed(&payload.label, 128),
        lines,
        keys,
        custom_settings: validate_custom(payload.custom_settings.as_deref())?,
    })
}

fn valid_number(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "*#+".contains(c))
}

pub(crate) fn validate_keys(keys: &[KeySpec]) -> Result<Vec<KeySpec>, String> {
    if keys.len() > super::KEYS_MAX {
        return Err(format!("at most {} keys", super::KEYS_MAX));
    }
    let mut out = Vec::with_capacity(keys.len());
    for key in keys {
        let value = key.value.trim().to_string();
        let value = match key.kind {
            KeyKind::Blf | KeyKind::SpeedDial => {
                if !valid_number(&value) {
                    return Err(format!("invalid key number: {value}"));
                }
                value
            }
            KeyKind::Dnd | KeyKind::None => String::new(),
        };
        let label: String = key
            .label
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        out.push(KeySpec {
            kind: key.kind,
            value,
            label: label.trim().to_string(),
        });
    }
    Ok(out)
}

/// A custom-settings template: empty means none; a syntax error is refused.
pub(crate) fn validate_custom(template: Option<&str>) -> Result<Option<String>, String> {
    let Some(template) = template.filter(|t| !t.trim().is_empty()) else {
        return Ok(None);
    };
    if template.len() > CUSTOM_SETTINGS_MAX {
        return Err(format!(
            "custom settings longer than {CUSTOM_SETTINGS_MAX} bytes"
        ));
    }
    vendors::check_custom(template).map_err(|e| format!("custom settings: {e}"))?;
    Ok(Some(template.to_string()))
}

async fn check_lines(db: &sea_orm::DatabaseConnection, lines: &[i64]) -> Result<(), Response> {
    let found = extension::Entity::find()
        .filter(extension::Column::Id.is_in(lines.to_vec()))
        .all(db)
        .await
        .map_err(server_error)?;
    if found.len() != lines.len() {
        return Err(json_error(StatusCode::BAD_REQUEST, "unknown extension"));
    }
    Ok(())
}

async fn mac_taken(
    db: &sea_orm::DatabaseConnection,
    mac: &str,
    except: Option<i64>,
) -> Result<bool, Response> {
    let existing = Entity::find()
        .filter(Column::Mac.eq(mac))
        .one(db)
        .await
        .map_err(server_error)?;
    Ok(existing.is_some_and(|d| Some(d.id) != except))
}

async fn create_device(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
    Json(payload): Json<DevicePayload>,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "write").await {
        return resp;
    }
    let input = match validate(&payload) {
        Ok(i) => i,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    let db = state.db();
    if let Err(resp) = check_lines(db, &input.lines).await {
        return resp;
    }
    match mac_taken(db, &input.mac, None).await {
        Ok(true) => return json_error(StatusCode::CONFLICT, "MAC address already assigned"),
        Ok(false) => {}
        Err(resp) => return resp,
    }
    let now = chrono::Utc::now();
    let window = settings(&state).setup_window();
    let active = ActiveModel {
        mac: Set(input.mac.clone()),
        vendor: Set(input.vendor.id().to_string()),
        model: Set(input.model),
        label: Set(input.label),
        lines: Set(json!(input.lines)),
        blf: Set(None),
        key_layout: Set(input.keys.map(|k| json!(k))),
        custom_settings: Set(input.custom_settings),
        secret_hash: Set(None),
        // A new device may set up right away.
        armed_until: Set(Some(now + window)),
        last_fetch_at: Set(None),
        last_ip: Set(None),
        last_user_agent: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    match active.insert(db).await {
        Ok(device) => {
            tracing::info!(
                mac = device.mac,
                user = user.username,
                "provisioning device added"
            );
            (StatusCode::CREATED, Json(device_json(&device, now))).into_response()
        }
        Err(e) => server_error(e),
    }
}

async fn update_device(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
    Path(id): Path<i64>,
    Json(payload): Json<DevicePayload>,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "write").await {
        return resp;
    }
    let input = match validate(&payload) {
        Ok(i) => i,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    let db = state.db();
    if let Err(resp) = check_lines(db, &input.lines).await {
        return resp;
    }
    let txn = match db.begin().await {
        Ok(t) => t,
        Err(e) => return server_error(e),
    };
    let device = match Entity::find_by_id(id).one(&txn).await {
        Ok(Some(d)) => d,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "device not found"),
        Err(e) => return server_error(e),
    };
    let mac_changed = device.mac != input.mac;
    if mac_changed {
        match Entity::find()
            .filter(Column::Mac.eq(&input.mac))
            .one(&txn)
            .await
        {
            Ok(Some(_)) => {
                return json_error(StatusCode::CONFLICT, "MAC address already assigned");
            }
            Ok(None) => {}
            Err(e) => return server_error(e),
        }
    }
    let now = chrono::Utc::now();
    let mut active: ActiveModel = device.into();
    if mac_changed {
        // Another phone: its password is unknown, it must set up again.
        active.secret_hash = Set(None);
        active.armed_until = Set(None);
    }
    active.mac = Set(input.mac);
    active.vendor = Set(input.vendor.id().to_string());
    active.model = Set(input.model);
    active.label = Set(input.label);
    active.lines = Set(json!(input.lines));
    // The key layout supersedes the older BLF list.
    active.blf = Set(None);
    active.key_layout = Set(input.keys.map(|k| json!(k)));
    active.custom_settings = Set(input.custom_settings);
    active.updated_at = Set(now);
    let device = match active.update(&txn).await {
        Ok(d) => d,
        Err(e) => return server_error(e),
    };
    if let Err(e) = txn.commit().await {
        return server_error(e);
    }
    tracing::info!(
        mac = device.mac,
        user = user.username,
        "provisioning device updated"
    );
    Json(device_json(&device, now)).into_response()
}

async fn delete_device(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "write").await {
        return resp;
    }
    match Entity::delete_by_id(id).exec(state.db()).await {
        Ok(r) if r.rows_affected == 0 => json_error(StatusCode::NOT_FOUND, "device not found"),
        Ok(_) => {
            tracing::info!(id, user = user.username, "provisioning device removed");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => server_error(e),
    }
}

async fn set_window(state: &ConsoleState, id: i64, open: bool, username: &str) -> Response {
    let db = state.db();
    let device = match Entity::find_by_id(id).one(db).await {
        Ok(Some(d)) => d,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "device not found"),
        Err(e) => return server_error(e),
    };
    let now = chrono::Utc::now();
    let mut active: ActiveModel = device.into();
    active.armed_until = Set(open.then(|| now + settings(state).setup_window()));
    if open {
        // The phone may have been reset: it gets a new password on setup.
        active.secret_hash = Set(None);
    }
    active.updated_at = Set(now);
    match active.update(db).await {
        Ok(device) => {
            tracing::info!(
                mac = device.mac,
                user = username,
                open,
                "provisioning setup window changed"
            );
            Json(device_json(&device, now)).into_response()
        }
        Err(e) => server_error(e),
    }
}

async fn arm_device(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "write").await {
        return resp;
    }
    set_window(&state, id, true, &user.username).await
}

async fn disarm_device(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "write").await {
        return resp;
    }
    set_window(&state, id, false, &user.username).await
}

#[derive(Debug, Deserialize)]
struct NotifyPayload {
    action: super::PhoneAction,
}

/// Make a phone fetch its configuration again or restart, through a SIP
/// `check-sync` NOTIFY to the registration of its first line.
async fn notify_device(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
    Path(id): Path<i64>,
    Json(payload): Json<NotifyPayload>,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "write").await {
        return resp;
    }
    let Some(app) = state.app_state() else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "SIP server not available");
    };
    let db = state.db();
    let device = match Entity::find_by_id(id).one(db).await {
        Ok(Some(d)) => d,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "device not found"),
        Err(e) => return server_error(e),
    };
    let Some(line_id) = device.line_ids().first().copied() else {
        return json_error(StatusCode::BAD_REQUEST, "device has no line");
    };
    let extension = match extension::Entity::find_by_id(line_id).one(db).await {
        Ok(Some(ext)) => ext.extension,
        Ok(None) => return json_error(StatusCode::BAD_REQUEST, "unknown extension"),
        Err(e) => return server_error(e),
    };
    let server = app.sip_server().inner.clone();
    let outcome = match super::notify_phone(&server, &extension, payload.action).await {
        Ok(outcome) => outcome,
        Err(e) => return server_error(e),
    };
    tracing::info!(
        mac = device.mac,
        extension,
        action = ?payload.action,
        ?outcome,
        user = user.username,
        "provisioning: check-sync sent"
    );
    let (name, status) = match outcome {
        super::NotifyOutcome::Accepted => ("accepted", None),
        super::NotifyOutcome::Refused(code) => ("refused", Some(code)),
        super::NotifyOutcome::NotRegistered => ("not_registered", None),
        super::NotifyOutcome::NoAnswer => ("no_answer", None),
    };
    Json(json!({ "outcome": name, "status": status })).into_response()
}

/// The configuration the device would get, with every password masked.
async fn preview_device(
    State(state): State<Arc<ConsoleState>>,
    headers: HeaderMap,
    AuthRequired(user): AuthRequired,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "read").await {
        return resp;
    }
    let Some(app) = state.app_state() else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "not available");
    };
    let device = match Entity::find_by_id(id).one(state.db()).await {
        Ok(Some(d)) => d,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "device not found"),
        Err(e) => return server_error(e),
    };
    let Some(vendor) = Vendor::from_id(&device.vendor) else {
        return json_error(StatusCode::BAD_REQUEST, "unknown vendor");
    };
    let (host, port) = super::request_host(&headers).unwrap_or(("pbx".to_string(), None));
    let origin = super::Origin {
        host,
        port,
        secure: false,
    };
    let ctx = super::Ctx::for_state(app);
    let mut data = match super::build_render_data(&ctx, &device, vendor, &origin, None).await {
        Ok(data) => data,
        Err(e) => return server_error(e),
    };
    const MASK: &str = "********";
    for line in &mut data.lines {
        line.password = MASK.to_string();
    }
    if let Some(pb) = &mut data.phonebook {
        pb.password = MASK.to_string();
    }
    match super::render_data(&ctx, &device, &data).await {
        Ok(rendered) => Json(json!({
            "body": rendered.body,
            "custom_errors": rendered.custom_errors,
        }))
        .into_response(),
        Err(e) => server_error(e),
    }
}

async fn list_vendor_settings(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "read").await {
        return resp;
    }
    match vendor_settings::Entity::find().all(state.db()).await {
        Ok(rows) => Json(json!({
            "settings": rows
                .into_iter()
                .map(|row| (row.vendor, row.custom_settings))
                .collect::<std::collections::BTreeMap<_, _>>(),
        }))
        .into_response(),
        Err(e) => server_error(e),
    }
}

#[derive(Debug, Deserialize)]
struct VendorSettingsPayload {
    custom_settings: Option<String>,
}

/// Store the settings added to every device of a vendor; empty removes them.
async fn save_vendor_settings(
    State(state): State<Arc<ConsoleState>>,
    AuthRequired(user): AuthRequired,
    Path(vendor): Path<String>,
    Json(payload): Json<VendorSettingsPayload>,
) -> Response {
    if let Err(resp) = state.require_permission(&user, "extensions", "write").await {
        return resp;
    }
    let Some(vendor) = Vendor::from_id(&vendor) else {
        return json_error(StatusCode::NOT_FOUND, "unknown vendor");
    };
    let template = match validate_custom(payload.custom_settings.as_deref()) {
        Ok(t) => t,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    let db = state.db();
    let id = vendor.id().to_string();
    let result = match template {
        None => vendor_settings::Entity::delete_by_id(id)
            .exec(db)
            .await
            .map(|_| ()),
        Some(template) => {
            let row = vendor_settings::ActiveModel {
                vendor: Set(id),
                custom_settings: Set(template),
                updated_at: Set(chrono::Utc::now()),
            };
            vendor_settings::Entity::insert(row)
                .on_conflict(
                    sea_orm::sea_query::OnConflict::column(vendor_settings::Column::Vendor)
                        .update_columns([
                            vendor_settings::Column::CustomSettings,
                            vendor_settings::Column::UpdatedAt,
                        ])
                        .to_owned(),
                )
                .exec(db)
                .await
                .map(|_| ())
        }
    };
    match result {
        Ok(()) => {
            tracing::info!(
                vendor = vendor.id(),
                user = user.username,
                "provisioning vendor settings saved"
            );
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => server_error(e),
    }
}

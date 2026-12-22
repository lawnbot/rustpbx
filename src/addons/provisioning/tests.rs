use super::*;
use crate::app::AppStateBuilder;
use crate::call::user::SipUser;
use crate::config::{BanConfig, Config, ProxyConfig, SecurityConfig, UserBackendConfig};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use base64::Engine as _;
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use std::net::SocketAddr;
use tower::ServiceExt;

const MAC: &str = "805ec0123456";
const LAN: &str = "192.168.10.20";

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .expect("bind ephemeral udp socket")
        .local_addr()
        .expect("local addr")
        .port()
}

fn sip_user(name: &str, password: &str) -> SipUser {
    SipUser {
        username: name.to_string(),
        password: Some(password.to_string()),
        enabled: true,
        ..Default::default()
    }
}

struct Fixture {
    app: Router,
    state: AppState,
    alice: i64,
    bob: i64,
    sip_port: u16,
}

async fn build(section: &str, bans: Option<BanConfig>) -> Fixture {
    let sip_port = free_udp_port();
    let mut config = Config {
        http_addr: "127.0.0.1:0".to_string(),
        database_url: "sqlite::memory:".to_string(),
        proxy: ProxyConfig {
            addr: "127.0.0.1".to_string(),
            udp_port: Some(sip_port),
            modules: Some(vec![]),
            addons: Some(vec![ADDON_ID.to_string()]),
            user_backends: vec![UserBackendConfig::Memory {
                users: Some(vec![sip_user("201", "pw-alice"), sip_user("202", "pw-bob")]),
            }],
            ..Default::default()
        },
        security: bans.map(|bans| SecurityConfig {
            bans,
            alerts: Default::default(),
        }),
        ..Default::default()
    };
    config.addons.insert(
        ADDON_ID.to_string(),
        toml::from_str::<toml::Value>(section).expect("provisioning section"),
    );
    let state = AppStateBuilder::new()
        .with_config(config)
        .with_skip_sip_bind()
        .build()
        .await
        .expect("build test app state");

    let mut ids = Vec::new();
    for (ext, name) in [("201", "Alice"), ("202", "Bob")] {
        let model = crate::models::extension::ActiveModel {
            extension: Set(ext.to_string()),
            display_name: Set(Some(name.to_string())),
            ..Default::default()
        }
        .insert(state.db())
        .await
        .expect("insert extension");
        ids.push(model.id);
    }
    Fixture {
        app: crate::app::create_router(state.clone()),
        state,
        alice: ids[0],
        bob: ids[1],
        sip_port,
    }
}

const LAN_ONLY: &str = r#"allowed_ips = ["192.168.10.0/24"]"#;

async fn add_device(
    state: &AppState,
    lines: Vec<i64>,
    armed_for: Option<chrono::Duration>,
) -> models::Model {
    let now = chrono::Utc::now();
    models::ActiveModel {
        mac: Set(MAC.to_string()),
        vendor: Set("yealink".to_string()),
        model: Set(Some("AX83H".to_string())),
        label: Set(None),
        lines: Set(serde_json::json!(lines)),
        blf: Set(None),
        secret_hash: Set(None),
        armed_until: Set(armed_for.map(|d| now + d)),
        last_fetch_at: Set(None),
        last_ip: Set(None),
        last_user_agent: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(state.db())
    .await
    .expect("insert device")
}

async fn device(state: &AppState) -> models::Model {
    models::Entity::find()
        .filter(models::Column::Mac.eq(MAC))
        .one(state.db())
        .await
        .unwrap()
        .expect("device row")
}

fn basic(user: &str, pass: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
    )
}

async fn fetch(app: &Router, uri: &str, ip: &str, auth: Option<String>) -> (StatusCode, String) {
    let mut req = Request::builder()
        .uri(uri)
        .method("GET")
        .header(header::HOST, "pbx.lan:8080")
        .header(
            header::USER_AGENT,
            "Yealink AX83H 151.86.0.5 80:5e:c0:12:34:56",
        );
    if let Some(auth) = auth {
        req = req.header(header::AUTHORIZATION, auth);
    }
    let mut req = req.body(Body::empty()).unwrap();
    let addr: SocketAddr = format!("{ip}:40000").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn value_of(body: &str, key: &str) -> Option<String> {
    body.lines()
        .find_map(|l| l.strip_prefix(&format!("{key} = ")))
        .map(str::to_string)
}

const DEVICE_URI: &str = "/provision/yealink/805ec0123456.cfg";

#[tokio::test]
async fn setup_window_delivers_accounts_and_a_device_password_once() {
    let fx = build(LAN_ONLY, None).await;
    add_device(
        &fx.state,
        vec![fx.alice, fx.bob],
        Some(chrono::Duration::minutes(30)),
    )
    .await;

    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        value_of(&body, "account.1.user_name").as_deref(),
        Some("201")
    );
    assert_eq!(
        value_of(&body, "account.1.password").as_deref(),
        Some("pw-alice")
    );
    assert_eq!(
        value_of(&body, "account.1.display_name").as_deref(),
        Some("Alice")
    );
    assert_eq!(
        value_of(&body, "account.2.user_name").as_deref(),
        Some("202")
    );
    assert_eq!(
        value_of(&body, "account.2.password").as_deref(),
        Some("pw-bob")
    );
    assert_eq!(
        value_of(&body, "account.1.sip_server.1.address").as_deref(),
        Some("pbx.lan")
    );
    assert_eq!(
        value_of(&body, "account.1.sip_server.1.port"),
        Some(fx.sip_port.to_string())
    );
    assert_eq!(
        value_of(&body, "static.auto_provision.server.url").as_deref(),
        Some("http://pbx.lan:8080/provision/yealink/")
    );
    assert_eq!(
        value_of(&body, "static.auto_provision.server.username").as_deref(),
        Some(MAC)
    );
    let secret = value_of(&body, "static.auto_provision.server.password")
        .expect("setup delivery carries the device password");
    assert_eq!(secret.len(), 64);

    let stored = device(&fx.state).await;
    assert_eq!(stored.secret_hash, Some(hash_secret(&secret)));
    assert_eq!(stored.last_ip.as_deref(), Some(LAN));
    assert!(stored.last_user_agent.as_deref().unwrap().contains("AX83H"));
    assert!(
        stored.is_armed(chrono::Utc::now()),
        "window stays open until the phone proves the password"
    );

    // Next fetch with the issued password: no new password, window closes.
    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, Some(basic(MAC, &secret))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        value_of(&body, "account.1.password").as_deref(),
        Some("pw-alice")
    );
    assert_eq!(
        value_of(&body, "static.auto_provision.server.password"),
        None
    );
    let stored = device(&fx.state).await;
    assert_eq!(stored.armed_until, None);
    assert_eq!(stored.secret_hash, Some(hash_secret(&secret)));

    // Window closed: anonymous fetches are challenged, never served.
    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!body.contains("pw-alice"));
}

#[tokio::test]
async fn issued_password_is_not_rotated_by_anonymous_fetches() {
    let fx = build(LAN_ONLY, None).await;
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(5)),
    )
    .await;
    let (_, first) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    let first = value_of(&first, "static.auto_provision.server.password").unwrap();

    // The phone asks without credentials first: challenged, not re-issued.
    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(!body.contains("pw-alice"));
    assert_eq!(
        device(&fx.state).await.secret_hash,
        Some(hash_secret(&first))
    );
}

#[tokio::test]
async fn reopened_window_lets_a_reset_phone_set_up_again() {
    let fx = build(LAN_ONLY, None).await;
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(5)),
    )
    .await;
    let (_, first) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    let first = value_of(&first, "static.auto_provision.server.password").unwrap();
    fetch(&fx.app, DEVICE_URI, LAN, Some(basic(MAC, &first))).await;
    assert_eq!(device(&fx.state).await.armed_until, None);

    // Console "allow setup": window open, password cleared.
    let mut active: models::ActiveModel = device(&fx.state).await.into();
    active.armed_until = Set(Some(chrono::Utc::now() + chrono::Duration::minutes(5)));
    active.secret_hash = Set(None);
    active.update(fx.state.db()).await.unwrap();

    let (status, second) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::OK);
    let second = value_of(&second, "static.auto_provision.server.password").unwrap();
    assert_ne!(first, second);
    let (status, _) = fetch(&fx.app, DEVICE_URI, LAN, Some(basic(MAC, &first))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = fetch(&fx.app, DEVICE_URI, LAN, Some(basic(MAC, &second))).await;
    assert_eq!(status, StatusCode::OK);
}

#[test]
fn access_decisions() {
    // (authenticated, presented, has_secret, armed)
    assert_eq!(decide(true, true, true, false), Decision::Serve);
    assert_eq!(decide(false, false, false, true), Decision::Setup);
    assert_eq!(decide(false, true, false, true), Decision::Setup);
    assert_eq!(decide(false, false, true, true), Decision::Challenge);
    assert_eq!(decide(false, true, true, true), Decision::Fail);
    assert_eq!(decide(false, true, true, false), Decision::Fail);
    assert_eq!(decide(false, false, true, false), Decision::Challenge);
    assert_eq!(decide(false, false, false, false), Decision::Closed);
    assert_eq!(decide(false, true, false, false), Decision::Closed);
}

#[tokio::test]
async fn yealink_boot_file_points_at_the_device_config() {
    let fx = build(LAN_ONLY, None).await;
    add_device(&fx.state, vec![fx.alice], None).await;
    let (status, body) = fetch(&fx.app, "/provision/yealink/805EC0123456.boot", LAN, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.starts_with("#!version:1.0.0.1\n"));
    assert!(
        body.contains("include:config \"http://pbx.lan:8080/provision/yealink/805ec0123456.cfg\"")
    );
    assert!(body.contains("\noverwrite_mode = 1\n"));
    assert!(!body.contains("pw-alice"));
    // Unknown devices and the common boot file are not served: the phone
    // then falls back to its .cfg files.
    let (status, _) = fetch(&fx.app, "/provision/yealink/805ec0999999.boot", LAN, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = fetch(&fx.app, "/provision/yealink/y000000000000.boot", LAN, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Outside the LAN: refused like every other file.
    let (status, _) = fetch(
        &fx.app,
        "/provision/yealink/805ec0123456.boot",
        "203.0.113.9",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn never_armed_device_is_refused() {
    let fx = build(LAN_ONLY, None).await;
    add_device(&fx.state, vec![fx.alice], None).await;
    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!body.contains("pw-alice"));
}

#[tokio::test]
async fn expired_window_is_closed() {
    let fx = build(LAN_ONLY, None).await;
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(-1)),
    )
    .await;
    let (status, _) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn requests_outside_the_lan_and_without_acl_are_refused() {
    let fx = build(LAN_ONLY, None).await;
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(30)),
    )
    .await;
    let (status, body) = fetch(&fx.app, DEVICE_URI, "203.0.113.9", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!body.contains("pw-alice"));
    // The refused request must not have consumed the window.
    assert_eq!(device(&fx.state).await.secret_hash, None);

    let fx = build("", None).await;
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(30)),
    )
    .await;
    let (status, _) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "an empty allowed_ips refuses everyone"
    );
}

#[tokio::test]
async fn unknown_mac_wrong_vendor_and_odd_files_are_not_found() {
    let fx = build(LAN_ONLY, None).await;
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(30)),
    )
    .await;
    for uri in [
        "/provision/yealink/805ec0999999.cfg",
        "/provision/snom/805ec0123456.xml",
        "/provision/acme/805ec0123456.cfg",
        "/provision/yealink/../../etc/passwd",
    ] {
        let (status, _) = fetch(&fx.app, uri, LAN, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
    assert_eq!(device(&fx.state).await.secret_hash, None);
}

#[tokio::test]
async fn common_file_is_served_without_secrets() {
    let fx = build(LAN_ONLY, None).await;
    let (status, body) = fetch(&fx.app, "/provision/yealink/y000000000000.cfg", LAN, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.starts_with("#!version:1.0.0.1"));
    assert!(!body.contains("password"));
}

#[tokio::test]
async fn wrong_device_passwords_lead_to_a_ban() {
    let fx = build(
        LAN_ONLY,
        Some(BanConfig {
            enabled: true,
            max_failures: 2,
            ..Default::default()
        }),
    )
    .await;
    add_device(&fx.state, vec![fx.alice], None).await;
    let mut active: models::ActiveModel = device(&fx.state).await.into();
    active.secret_hash = Set(Some(hash_secret("right")));
    active.update(fx.state.db()).await.unwrap();

    for _ in 0..2 {
        let (status, _) = fetch(&fx.app, DEVICE_URI, LAN, Some(basic(MAC, "wrong"))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _) = fetch(&fx.app, DEVICE_URI, LAN, Some(basic(MAC, "right"))).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "banned source is refused even with the right password"
    );
}

#[tokio::test]
async fn department_colleagues_become_blf_keys() {
    use crate::models::{department, extension_department};
    let fx = build(LAN_ONLY, None).await;
    let now = chrono::Utc::now();
    let dept = department::ActiveModel {
        name: Set("Sales".to_string()),
        ..Default::default()
    }
    .insert(fx.state.db())
    .await
    .expect("insert department");
    for ext in [fx.alice, fx.bob] {
        extension_department::ActiveModel {
            extension_id: Set(ext),
            department_id: Set(dept.id),
            created_at: Set(now),
        }
        .insert(fx.state.db())
        .await
        .expect("link department");
    }
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(30)),
    )
    .await;
    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value_of(&body, "linekey.2.type").as_deref(), Some("16"));
    assert_eq!(value_of(&body, "linekey.2.value").as_deref(), Some("202"));
    assert_eq!(value_of(&body, "linekey.2.label").as_deref(), Some("Bob"));
    assert!(
        !body.contains("linekey.3."),
        "own extension is not a BLF key"
    );
}

#[test]
fn console_payload_validation() {
    use super::console::{DevicePayload, validate};
    use super::models::{KeyKind, KeySpec};
    let payload = |mac: &str, vendor: &str, lines: Vec<i64>| DevicePayload {
        mac: Some(mac.to_string()),
        vendor: Some(vendor.to_string()),
        model: Some("  AX83H ".to_string()),
        label: Some(String::new()),
        lines,
        blf: None,
        keys: None,
        custom_settings: None,
    };
    let ok = validate(&payload("80:5E:C0:12:34:56", "yealink", vec![3, 3, 4])).unwrap();
    assert_eq!(ok.mac, MAC);
    assert_eq!(ok.lines, vec![3, 4]);
    assert_eq!(ok.model.as_deref(), Some("AX83H"));
    assert_eq!(ok.label, None);
    assert!(validate(&payload("80:5E:C0", "yealink", vec![1])).is_err());
    assert!(validate(&payload(MAC, "alcatel", vec![1])).is_err());
    assert!(validate(&payload(MAC, "yealink", vec![])).is_err());
    assert!(validate(&payload(MAC, "fanvil", vec![1, 2])).is_err());
    let mut bad_blf = payload(MAC, "yealink", vec![1]);
    bad_blf.blf = Some(vec!["101".into(), "1\n02".into()]);
    assert!(validate(&bad_blf).is_err());

    // The older BLF list becomes a key layout.
    let mut old_blf = payload(MAC, "yealink", vec![1]);
    old_blf.blf = Some(vec!["101".into(), " ".into()]);
    let keys = validate(&old_blf).unwrap().keys.unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(
        (keys[0].kind, keys[0].value.as_str()),
        (KeyKind::Blf, "101")
    );

    let mut layout = payload(MAC, "yealink", vec![1]);
    layout.keys = Some(vec![
        KeySpec {
            kind: KeyKind::SpeedDial,
            value: " 7000 ".into(),
            label: "Lager\n".into(),
        },
        KeySpec {
            kind: KeyKind::Dnd,
            value: "ignored".into(),
            label: String::new(),
        },
    ]);
    let keys = validate(&layout).unwrap().keys.unwrap();
    assert_eq!(keys[0].value, "7000");
    assert_eq!(keys[0].label, "Lager", "no control characters in labels");
    assert_eq!(keys[1].value, "", "a DND key has no number");
    layout.keys = Some(vec![KeySpec {
        kind: KeyKind::Blf,
        value: String::new(),
        label: String::new(),
    }]);
    assert!(validate(&layout).is_err(), "a BLF key needs an extension");

    let mut custom = payload(MAC, "yealink", vec![1]);
    custom.custom_settings = Some("lang.gui = {{ language }}".into());
    assert!(validate(&custom).unwrap().custom_settings.is_some());
    custom.custom_settings = Some("   ".into());
    assert_eq!(validate(&custom).unwrap().custom_settings, None);
    custom.custom_settings = Some("lang.gui = {{ language".into());
    assert!(validate(&custom).is_err(), "a syntax error is refused");
}

#[tokio::test]
async fn key_layout_and_custom_settings_reach_the_phone() {
    let fx = build(LAN_ONLY, None).await;
    let mut active: models::ActiveModel = add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(30)),
    )
    .await
    .into();
    active.key_layout = Set(Some(serde_json::json!([
        { "kind": "blf", "value": "202" },
        { "kind": "speed_dial", "value": "7000", "label": "Lager" },
        { "kind": "dnd" },
    ])));
    active.custom_settings = Set(Some("lang.gui = English\n".into()));
    active.update(fx.state.db()).await.expect("store layout");
    vendor_settings::ActiveModel {
        vendor: Set("yealink".into()),
        custom_settings: Set("static.security.user_password = user:{{ mac }}\n".into()),
        updated_at: Set(chrono::Utc::now()),
    }
    .insert(fx.state.db())
    .await
    .expect("store vendor settings");

    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value_of(&body, "linekey.2.type").as_deref(), Some("16"));
    assert_eq!(value_of(&body, "linekey.2.label").as_deref(), Some("Bob"));
    assert_eq!(value_of(&body, "linekey.3.type").as_deref(), Some("13"));
    assert_eq!(value_of(&body, "linekey.3.label").as_deref(), Some("Lager"));
    assert_eq!(value_of(&body, "linekey.4.type").as_deref(), Some("5"));
    assert_eq!(value_of(&body, "lang.gui").as_deref(), Some("English"));
    assert_eq!(
        value_of(&body, "static.security.user_password").as_deref(),
        Some(format!("user:{MAC}").as_str())
    );
}

#[tokio::test]
async fn broken_custom_settings_leave_the_configuration_intact() {
    let fx = build(LAN_ONLY, None).await;
    let mut active: models::ActiveModel = add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(30)),
    )
    .await
    .into();
    // Stored past the console's check, e.g. by an older version.
    active.custom_settings = Set(Some("lang.gui = {{ language".into()));
    active.update(fx.state.db()).await.expect("store settings");

    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        value_of(&body, "account.1.user_name").as_deref(),
        Some("201")
    );
    assert!(!body.contains("Custom settings"), "{body}");
}

#[test]
fn host_header_parsing() {
    let mut h = HeaderMap::new();
    h.insert(header::HOST, HeaderValue::from_static("pbx.lan:8080"));
    assert_eq!(request_host(&h), Some(("pbx.lan".into(), Some(8080))));
    h.insert(header::HOST, HeaderValue::from_static("[fd00::1]:443"));
    assert_eq!(request_host(&h), Some(("[fd00::1]".into(), Some(443))));
    h.insert(header::HOST, HeaderValue::from_static("10.0.0.5"));
    assert_eq!(request_host(&h), Some(("10.0.0.5".into(), None)));
}

#[test]
fn key_sync_follows_the_pbx_setting() {
    use super::key_sync_in;
    assert!(key_sync_in(
        &serde_json::json!({ "feature_codes": { "enabled": true, "key_sync": true } })
    ));
    assert!(!key_sync_in(
        &serde_json::json!({ "feature_codes": { "key_sync": false } })
    ));
    assert!(!key_sync_in(&serde_json::json!({ "udp_port": 5060 })));
}

#[tokio::test]
async fn feature_key_sync_can_be_forced_on() {
    for (section, expected) in [
        (LAN_ONLY.to_string(), "0"),
        (format!("{LAN_ONLY}\nfeature_key_sync = true"), "1"),
    ] {
        let fx = build(&section, None).await;
        add_device(
            &fx.state,
            vec![fx.alice],
            Some(chrono::Duration::minutes(30)),
        )
        .await;
        let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            value_of(&body, "features.feature_key_sync.enable").as_deref(),
            Some(expected),
            "{section}"
        );
    }
}

#[test]
fn pickup_code_follows_the_pbx_prefix() {
    use super::pickup_prefix_in;
    assert_eq!(
        pickup_prefix_in(&serde_json::json!({ "pickup_prefix": "**" })).as_deref(),
        Some("**")
    );
    assert_eq!(
        pickup_prefix_in(&serde_json::json!({ "udp_port": 5060 })),
        None
    );
}

#[test]
fn device_ip_is_the_registration_of_the_phone_not_of_a_softphone() {
    use rsipstack::transport::SipAddr;
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let binding = |ip: &str, agent: &str, age: u64| crate::call::Location {
        destination: Some(SipAddr::from(
            format!("{ip}:5060").parse::<SocketAddr>().unwrap(),
        )),
        user_agent: Some(agent.to_string()),
        last_modified: now.checked_sub(Duration::from_secs(age)),
        ..Default::default()
    };
    let fetch = Some("Yealink SIP-T73U 1.2.3.4 80:5e:c0:12:34:56");
    let old = binding("192.0.2.10", "Yealink SIP-T73U 1.2.3.4", 50);
    let new = binding("192.0.2.20", "Yealink SIP-T73U 1.2.3.4", 5);
    let handset = binding("192.0.2.30", "Yealink AX83H 1.2.3.4", 1);
    let softphone = binding("192.0.2.40", "Softphone 1.0", 0);

    // The address just moved to wins over the binding about to expire.
    let all = [old, new, handset, softphone.clone()];
    assert_eq!(
        device_ip(&all, Vendor::Yealink, fetch).as_deref(),
        Some("192.0.2.20")
    );
    // Without a fetch yet: the latest registration of the vendor.
    assert_eq!(
        device_ip(&all, Vendor::Yealink, None).as_deref(),
        Some("192.0.2.30")
    );
    assert_eq!(device_ip(&[softphone], Vendor::Yealink, fetch), None);
}

#[tokio::test]
async fn require_tls_refuses_plain_http() {
    let fx = build(
        r#"allowed_ips = ["192.168.10.0/24"]
require_tls = true"#,
        None,
    )
    .await;
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(30)),
    )
    .await;

    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, "HTTPS required");
    assert!(
        device(&fx.state).await.secret_hash.is_none(),
        "a refused request must not set a device password"
    );
}

#[tokio::test]
async fn vendor_template_in_template_dir_replaces_the_built_in_one() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("yealink.j2"),
        "#!version:1.0.0.1\ncustom.mac = {{ mac }}\ncustom.user = {{ lines[0].extension }}\n",
    )
    .expect("write template");
    let section = format!(
        "allowed_ips = [\"192.168.10.0/24\"]\ntemplate_dir = '{}'",
        dir.path().display()
    );
    let fx = build(&section, None).await;
    add_device(
        &fx.state,
        vec![fx.alice],
        Some(chrono::Duration::minutes(30)),
    )
    .await;

    let (status, body) = fetch(&fx.app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(value_of(&body, "custom.mac").as_deref(), Some(MAC));
    assert_eq!(value_of(&body, "custom.user").as_deref(), Some("201"));
    assert_eq!(
        value_of(&body, "account.1.user_name"),
        None,
        "the built-in template must not be rendered as well"
    );
}

#[tokio::test]
async fn addon_is_not_mounted_unless_listed() {
    let mut config = Config {
        http_addr: "127.0.0.1:0".to_string(),
        database_url: "sqlite::memory:".to_string(),
        proxy: ProxyConfig {
            addr: "127.0.0.1".to_string(),
            udp_port: Some(free_udp_port()),
            modules: Some(vec![]),
            ..Default::default()
        },
        ..Default::default()
    };
    config.addons.insert(
        ADDON_ID.to_string(),
        toml::from_str::<toml::Value>(LAN_ONLY).expect("provisioning section"),
    );
    let state = AppStateBuilder::new()
        .with_config(config)
        .with_skip_sip_bind()
        .build()
        .await
        .expect("build test app state");
    let app = crate::app::create_router(state);

    let (status, _) = fetch(&app, DEVICE_URI, LAN, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Every locale file parses on its own and has exactly the keys of `en`, so
/// no language falls back to another one.
#[test]
fn every_locale_has_every_key() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = manifest_dir.join("src/addons/provisioning/locales");
    let keys = |code: &str| -> std::collections::BTreeSet<String> {
        let path = dir.join(format!("{code}.toml"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let table: toml::Table =
            toml::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
        table["provisioning"]
            .as_table()
            .expect("[provisioning] table")
            .keys()
            .cloned()
            .collect()
    };
    let en = keys("en");
    for code in ["de", "zh", "ar", "ja"] {
        assert_eq!(keys(code), en, "keys of {code}.toml differ from en.toml");
    }
}

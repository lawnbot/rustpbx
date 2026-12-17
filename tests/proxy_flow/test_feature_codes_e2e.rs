//! Feature codes dialed on the phone: `*78` switches DND on (stored on the
//! extension and shown in presence), `*72<nr>` forwards, and forwarding to
//! an external number is refused by default.

use anyhow::Result;
use rustpbx::config::{FeatureCodesConfig, MediaProxyMode};
use rustpbx::models::extension;
use rustpbx::proxy::cluster_event::EventSource;
use rustpbx::proxy::presence::{PresenceState, PresenceStatus};
use sea_orm::{ActiveModelTrait, ColumnTrait, Database, EntityTrait, QueryFilter, Set};
use sea_orm_migration::MigratorTrait;
use std::sync::Arc;

use crate::common::e2e_test_server::{E2eTestServer, E2eTestServerInject};
use crate::common::rtp_utils::RtpReceiver;
use crate::common::test_helpers::{make_sdp, test_proxy_config};

async fn server() -> Result<(Arc<E2eTestServer>, sea_orm::DatabaseConnection)> {
    let db = Database::connect("sqlite::memory:").await?;
    // The proxy data context loads trunks, routes, ... from the same DB.
    rustpbx::models::migration::Migrator::up(&db, None).await?;
    for ext in ["alice", "bob", "1002"] {
        extension::ActiveModel {
            extension: Set(ext.to_string()),
            ..Default::default()
        }
        .insert(&db)
        .await?;
    }
    let mut cfg = test_proxy_config(15063);
    cfg.media_proxy = MediaProxyMode::All;
    cfg.feature_codes = FeatureCodesConfig {
        enabled: true,
        key_sync: true,
        ..Default::default()
    };
    let inject = E2eTestServerInject {
        database: Some(db.clone()),
        register_presence: true,
        ..Default::default()
    };
    Ok((
        Arc::new(E2eTestServer::start_with_inject(cfg, inject).await?),
        db,
    ))
}

async fn row(db: &sea_orm::DatabaseConnection, ext: &str) -> extension::Model {
    extension::Entity::find()
        .filter(extension::Column::Extension.eq(ext))
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn star78_switches_dnd_on_and_is_confirmed() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let (server, db) = server().await?;
    let alice = server.create_ua("alice").await?;
    // The test locator does not feed presence; a registered phone is Idle.
    // (DND is only projected onto online phones.)
    server
        .server_ref
        .presence_manager
        .update_state(
            "alice",
            PresenceState {
                status: PresenceStatus::Idle,
                ..Default::default()
            },
            &EventSource::Local,
        )
        .await;

    let receiver = RtpReceiver::bind(0).await?;
    let answered = alice
        .make_call("*78", Some(make_sdp(receiver.port()?)))
        .await;
    assert!(
        answered.is_ok(),
        "the feature code is answered: {answered:?}"
    );

    assert!(
        row(&db, "alice").await.do_not_disturb,
        "DND stored on the extension"
    );
    assert_eq!(
        server.server_ref.presence_manager.get_state("alice").status,
        PresenceStatus::Dnd,
        "DND shown in presence"
    );
    server.stop();
    Ok(())
}

#[tokio::test]
async fn star72_forwards_to_an_extension_but_not_outside() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let (server, db) = server().await?;
    let alice = server.create_ua("alice").await?;

    let receiver = RtpReceiver::bind(0).await?;
    alice
        .make_call("*721002", Some(make_sdp(receiver.port()?)))
        .await?;
    let model = row(&db, "alice").await;
    assert_eq!(model.call_forwarding_mode.as_deref(), Some("always"));
    assert_eq!(model.call_forwarding_destination.as_deref(), Some("1002"));

    let refused = alice
        .make_call("*72*004930123456", Some(make_sdp(receiver.port()?)))
        .await;
    let err = refused.expect_err("an external target is refused");
    assert!(err.to_string().contains("403"), "expected 403, got: {err}");
    assert_eq!(
        row(&db, "alice")
            .await
            .call_forwarding_destination
            .as_deref(),
        Some("1002"),
        "a refused code leaves the forwarding unchanged"
    );
    server.stop();
    Ok(())
}

/// A phone's side of `as-feature-event`, as plain SIP over UDP.
struct FeaturePhone {
    socket: tokio::net::UdpSocket,
    server: std::net::SocketAddr,
    call_id: String,
    cseq: u32,
    /// NOTIFYs received so far, also those read while waiting for a response.
    notifies: std::sync::atomic::AtomicUsize,
}

impl FeaturePhone {
    async fn new(server: std::net::SocketAddr) -> Result<Self> {
        Ok(Self {
            socket: tokio::net::UdpSocket::bind("127.0.0.1:0").await?,
            server,
            call_id: uuid::Uuid::new_v4().simple().to_string(),
            cseq: 0,
            notifies: Default::default(),
        })
    }

    /// SUBSCRIBE as `from` for `line`; returns the status code and the To tag.
    async fn subscribe(
        &mut self,
        from: &str,
        line: &str,
        to_tag: Option<&str>,
        login: Option<(&str, &str)>,
        body: &str,
    ) -> Result<(u16, Option<String>)> {
        use rsipstack::sip::{Method, Uri, headers::auth::Algorithm, services::DigestGenerator};
        self.cseq += 1;
        let local = self.socket.local_addr()?;
        let uri = format!("sip:{line}@{}", self.server.ip());
        let realm = self.server.ip().to_string();
        let auth = match login {
            Some((username, password)) => {
                let response = DigestGenerator {
                    username,
                    password,
                    algorithm: Algorithm::Md5,
                    nonce: "n",
                    method: &Method::Subscribe,
                    uri: &Uri::try_from(uri.as_str())?,
                    realm: &realm,
                    qop: None,
                }
                .compute();
                format!(
                    "Proxy-Authorization: Digest username=\"{username}\", realm=\"{realm}\", \
                     nonce=\"n\", uri=\"{uri}\", response=\"{response}\", algorithm=MD5\r\n"
                )
            }
            None => String::new(),
        };
        let to_tag = to_tag.map(|t| format!(";tag={t}")).unwrap_or_default();
        let message = format!(
            "SUBSCRIBE {uri} SIP/2.0\r\n\
             Via: SIP/2.0/UDP {local};rport;branch=z9hG4bK{branch}\r\n\
             Max-Forwards: 70\r\n\
             From: <sip:{from}@{realm}>;tag=phone\r\n\
             To: <sip:{line}@{realm}>{to_tag}\r\n\
             Call-ID: {call_id}\r\n\
             CSeq: {cseq} SUBSCRIBE\r\n\
             Contact: <sip:{from}@{local}>\r\n\
             Event: as-feature-event\r\n\
             Expires: 300\r\n\
             {auth}Content-Type: application/x-as-feature-event+xml\r\n\
             Content-Length: {len}\r\n\r\n{body}",
            branch = uuid::Uuid::new_v4().simple(),
            call_id = self.call_id,
            cseq = self.cseq,
            len = body.len(),
        );
        self.socket.send_to(message.as_bytes(), self.server).await?;
        let cseq = format!("{} SUBSCRIBE", self.cseq);
        loop {
            let text = self.receive().await?;
            // Skip NOTIFYs (answered in `receive`) and provisional responses.
            if !text.starts_with("SIP/2.0")
                || text.starts_with("SIP/2.0 1")
                || !text.contains(&cseq)
            {
                continue;
            }
            let status = text[8..11].parse()?;
            let tag = text
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("to:"))
                .and_then(|l| l.split_once(";tag="))
                .map(|(_, t)| t.trim().to_string());
            return Ok((status, tag));
        }
    }

    /// Next datagram; a NOTIFY is answered with 200.
    async fn receive(&self) -> Result<String> {
        let mut buf = vec![0u8; 65535];
        let (n, peer) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.socket.recv_from(&mut buf),
        )
        .await??;
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        if text.starts_with("NOTIFY") {
            self.notifies
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut ok = String::from("SIP/2.0 200 OK\r\n");
            for line in text.lines().take_while(|l| !l.is_empty()) {
                let name = line
                    .split(':')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if ["via", "from", "to", "call-id", "cseq"].contains(&name.as_str()) {
                    ok.push_str(line);
                    ok.push_str("\r\n");
                }
            }
            ok.push_str("Content-Length: 0\r\n\r\n");
            self.socket.send_to(ok.as_bytes(), peer).await?;
        }
        Ok(text)
    }

    /// Read until nothing arrives for `quiet`; returns the NOTIFY count.
    async fn notifies_until_quiet(&self, quiet: std::time::Duration) -> Result<usize> {
        let mut buf = vec![0u8; 65535];
        loop {
            match tokio::time::timeout(quiet, self.socket.peek_from(&mut buf)).await {
                Ok(peeked) => {
                    peeked?;
                    self.receive().await?;
                }
                Err(_) => return Ok(self.notifies.load(std::sync::atomic::Ordering::SeqCst)),
            }
        }
    }

    async fn wait_notify(&self, wanted: &str) -> Result<()> {
        loop {
            let text = self.receive().await?;
            if text.starts_with("NOTIFY") && text.contains(wanted) {
                return Ok(());
            }
        }
    }
}

const DND_ON: &str = "<SetDoNotDisturb xmlns=\"http://www.ecma-international.org/standards/ecma-323/csta/ed3\">\
    <device></device><doNotDisturbOn>true</doNotDisturbOn></SetDoNotDisturb>";

/// The DND key works end to end: the PBX asks for a login, applies the key
/// press and confirms it with a NOTIFY.
#[tokio::test]
async fn dnd_key_needs_a_login_and_switches_dnd() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let (server, db) = server().await?;
    let mut phone = FeaturePhone::new(server.proxy_addr).await?;

    let (status, _) = phone
        .subscribe("alice", "alice", None, None, DND_ON)
        .await?;
    assert_eq!(status, 407, "without a login the phone is challenged");
    assert!(!row(&db, "alice").await.do_not_disturb);

    let login = Some(("alice", "password123"));
    let (status, _) = phone
        .subscribe("alice", "alice", None, login, DND_ON)
        .await?;
    assert_eq!(status, 200);
    phone
        .wait_notify("<doNotDisturbOn>true</doNotDisturbOn>")
        .await?;
    assert!(row(&db, "alice").await.do_not_disturb);
    server.stop();
    Ok(())
}

/// A colleague with a valid login cannot press another line's keys, also not
/// inside a dialog the PBX has already authenticated.
#[tokio::test]
async fn dnd_key_of_another_line_is_refused() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let (server, db) = server().await?;
    let mut phone = FeaturePhone::new(server.proxy_addr).await?;

    let login = Some(("bob", "password456"));
    let (status, tag) = phone
        .subscribe("alice", "alice", None, login, DND_ON)
        .await?;
    assert_eq!(status, 403);
    let tag = tag.unwrap_or_else(|| "x".to_string());
    let (status, _) = phone
        .subscribe("alice", "alice", Some(&tag), None, DND_ON)
        .await?;
    assert_eq!(status, 407, "the dialog cache must not vouch for the line");
    assert!(!row(&db, "alice").await.do_not_disturb);
    server.stop();
    Ok(())
}

/// DND changed outside the phone (REST API, console) reaches the phone's
/// DND key at once: the PBX sends a NOTIFY with the stored state.
#[tokio::test]
async fn dnd_set_through_the_api_updates_the_dnd_key() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let (server, db) = server().await?;
    let mut phone = FeaturePhone::new(server.proxy_addr).await?;
    let login = Some(("alice", "password123"));
    let (status, _) = phone.subscribe("alice", "alice", None, login, "").await?;
    assert_eq!(status, 200);
    phone
        .wait_notify("<doNotDisturbOn>false</doNotDisturbOn>")
        .await?;

    // What PATCH /api/extensions/{id} with "do_not_disturb": true does.
    let mut active: extension::ActiveModel = row(&db, "alice").await.into();
    active.do_not_disturb = Set(true);
    active.update(&db).await?;
    rustpbx::proxy::feature_codes::stored_state_changed(
        &server.server_ref,
        "alice",
        Some(true),
        false,
    )
    .await;
    phone
        .wait_notify("<doNotDisturbOn>true</doNotDisturbOn>")
        .await?;
    server.stop();
    Ok(())
}

/// One NOTIFY per feature: DND and the three forwardings.
const FULL_STATE: usize = 4;
const QUIET: std::time::Duration = std::time::Duration::from_millis(800);

/// A key press reaches the phone's dialog once: the stored change pushes the
/// state to every subscriber, so the SUBSCRIBE must not send it again.
#[tokio::test]
async fn dnd_key_press_sends_the_state_once() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let (server, db) = server().await?;
    let mut phone = FeaturePhone::new(server.proxy_addr).await?;
    let login = Some(("alice", "password123"));
    let (status, _) = phone
        .subscribe("alice", "alice", None, login, DND_ON)
        .await?;
    assert_eq!(status, 200);
    assert_eq!(phone.notifies_until_quiet(QUIET).await?, FULL_STATE);
    assert!(row(&db, "alice").await.do_not_disturb);
    server.stop();
    Ok(())
}

/// Switching off a forwarding that is already off stores nothing, yet the
/// phone still gets the state once, so its key falls back.
#[tokio::test]
async fn forward_off_without_forwarding_still_answers_once() -> Result<()> {
    let _ = tracing_subscriber::fmt::try_init();
    let (server, _db) = server().await?;
    let mut phone = FeaturePhone::new(server.proxy_addr).await?;
    let login = Some(("alice", "password123"));
    let forward_off = "<SetForwarding xmlns=\"http://www.ecma-international.org/standards/ecma-323/csta/ed3\">\
        <device>alice</device><forwardingType>forwardImmediate</forwardingType>\
        <activateForward>false</activateForward><forwardDN></forwardDN></SetForwarding>";
    let (status, _) = phone
        .subscribe("alice", "alice", None, login, forward_off)
        .await?;
    assert_eq!(status, 200);
    assert_eq!(phone.notifies_until_quiet(QUIET).await?, FULL_STATE);
    server.stop();
    Ok(())
}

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
        ..Default::default()
    };
    let inject = E2eTestServerInject {
        database: Some(db.clone()),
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

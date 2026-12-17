//! Phone-side switches for Do-Not-Disturb and call forwarding.
//!
//! Two ways in, one state:
//! * **Feature codes** dialed on the phone (`*78`, `*72 1002`, …), see
//!   [`crate::config::FeatureCodesConfig`].
//! * **Feature-key sync** (`Event: as-feature-event`), where the phone's own
//!   DND / forward keys mirror the PBX, see [`crate::proxy::as_feature_event`].
//!
//! The state lives on the extension row: `do_not_disturb` and the
//! `call_forwarding_*` columns the console edits too. DND is also projected
//! into presence (`dnd`) so BLF lamps and `dnd_action` see it; the
//! persistent flag is what survives a phone reboot.

use crate::config::FeatureCodesConfig;
use crate::models::extension;
use crate::proxy::presence::PresenceManager;
use crate::proxy::server::SipServerInner;
use crate::proxy::user::UserBackend;
use anyhow::{Result, anyhow};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

/// The three forwarding conditions phones know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardKind {
    Always,
    Busy,
    NoAnswer,
}

impl ForwardKind {
    pub const ALL: [ForwardKind; 3] = [Self::Always, Self::Busy, Self::NoAnswer];

    /// The `call_forwarding_mode` column value.
    pub fn mode(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Busy => "when_busy",
            Self::NoAnswer => "when_not_answered",
        }
    }

    pub fn from_mode(mode: &str) -> Option<Self> {
        match mode.trim().to_ascii_lowercase().as_str() {
            "always" => Some(Self::Always),
            "when_busy" | "busy" => Some(Self::Busy),
            "when_not_answered" | "no_answer" => Some(Self::NoAnswer),
            _ => None,
        }
    }
}

/// What a dialed feature code asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureRequest {
    /// `Some(on)` sets DND, `None` toggles it.
    Dnd(Option<bool>),
    ForwardOn(ForwardKind, String),
    ForwardOff(ForwardKind),
    /// A forwarding code without a usable target.
    Incomplete,
}

/// Match a dialed number against the configured codes.
pub fn parse(cfg: &FeatureCodesConfig, dialed: &str) -> Option<FeatureRequest> {
    if !cfg.enabled {
        return None;
    }
    let dialed = dialed.trim();
    let exact: [(&str, FeatureRequest); 6] = [
        (&cfg.dnd_on, FeatureRequest::Dnd(Some(true))),
        (&cfg.dnd_off, FeatureRequest::Dnd(Some(false))),
        (&cfg.dnd_toggle, FeatureRequest::Dnd(None)),
        (
            &cfg.forward_always_off,
            FeatureRequest::ForwardOff(ForwardKind::Always),
        ),
        (
            &cfg.forward_busy_off,
            FeatureRequest::ForwardOff(ForwardKind::Busy),
        ),
        (
            &cfg.forward_no_answer_off,
            FeatureRequest::ForwardOff(ForwardKind::NoAnswer),
        ),
    ];
    for (code, request) in exact {
        if !code.is_empty() && dialed == code {
            return Some(request);
        }
    }
    // Longest prefix first, so `*72` never shadows a longer configured code.
    let mut prefixes: Vec<(&str, ForwardKind)> = vec![
        (&cfg.forward_always_on, ForwardKind::Always),
        (&cfg.forward_busy_on, ForwardKind::Busy),
        (&cfg.forward_no_answer_on, ForwardKind::NoAnswer),
    ];
    prefixes.retain(|(code, _)| !code.is_empty());
    prefixes.sort_by_key(|(code, _)| std::cmp::Reverse(code.len()));
    for (code, kind) in prefixes {
        if let Some(rest) = dialed.strip_prefix(code) {
            let target = rest.strip_prefix('*').unwrap_or(rest);
            return Some(match valid_target(target) {
                true => FeatureRequest::ForwardOn(kind, target.to_string()),
                false => FeatureRequest::Incomplete,
            });
        }
    }
    None
}

/// The dialed user part with the keypad characters phones percent-encode
/// (`%2A` = `*`, `%23` = `#`) restored.
pub fn decode_dialed(user: &str) -> String {
    user.replace("%2A", "*")
        .replace("%2a", "*")
        .replace("%23", "#")
}

/// A forwarding target dialed on a keypad: digits with an optional `+`.
pub fn valid_target(target: &str) -> bool {
    let digits = target.strip_prefix('+').unwrap_or(target);
    !digits.is_empty() && digits.len() <= 32 && digits.bytes().all(|b| b.is_ascii_digit())
}

/// DND and forwarding of one extension, as phones see them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeatureState {
    pub dnd: bool,
    /// The active forwarding, if any (the PBX keeps one at a time).
    pub forward: Option<(ForwardKind, String)>,
    /// Ring time before no-answer forwarding, seconds.
    pub no_answer_secs: Option<i32>,
}

impl FeatureState {
    fn from_model(model: &extension::Model) -> Self {
        let forward = model
            .call_forwarding_mode
            .as_deref()
            .and_then(ForwardKind::from_mode)
            .zip(
                model
                    .call_forwarding_destination
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                    .map(str::to_string),
            );
        Self {
            dnd: model.do_not_disturb,
            forward,
            no_answer_secs: model.call_forwarding_timeout,
        }
    }

    /// Target for `kind`, when that kind is the active forwarding.
    pub fn forward_to(&self, kind: ForwardKind) -> Option<&str> {
        match &self.forward {
            Some((active, target)) if *active == kind => Some(target),
            _ => None,
        }
    }
}

/// Why a change was refused (answered to the phone, never applied).
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The caller is not a provisioned extension (memory/HTTP users).
    NotAnExtension,
    /// External target while `allow_external_forwarding = false`, or the
    /// caller's own number.
    TargetNotAllowed,
}

/// What a change touches: the extension table, presence and the user cache.
pub struct FeatureContext<'a> {
    pub db: &'a sea_orm::DatabaseConnection,
    pub presence: &'a PresenceManager,
    pub users: &'a dyn UserBackend,
}

impl<'a> FeatureContext<'a> {
    pub fn of(server: &'a SipServerInner) -> Result<Self> {
        Ok(Self {
            db: server
                .database
                .as_ref()
                .ok_or_else(|| anyhow!("feature codes need the extension database"))?,
            presence: &server.presence_manager,
            users: server.user_backend.as_ref(),
        })
    }
}

async fn find_extension(
    db: &sea_orm::DatabaseConnection,
    user: &str,
) -> Result<Option<extension::Model>> {
    Ok(extension::Entity::find()
        .filter(extension::Column::Extension.eq(user))
        .one(db)
        .await?)
}

/// Current DND / forwarding of `user`; `None` when it is no extension.
pub async fn load_state(server: &SipServerInner, user: &str) -> Result<Option<FeatureState>> {
    load_state_in(&FeatureContext::of(server)?, user).await
}

pub async fn load_state_in(ctx: &FeatureContext<'_>, user: &str) -> Result<Option<FeatureState>> {
    Ok(find_extension(ctx.db, user)
        .await?
        .as_ref()
        .map(FeatureState::from_model))
}

/// Switch DND (`None` = toggle). Returns the new state.
pub async fn set_dnd(
    server: &SipServerInner,
    user: &str,
    on: Option<bool>,
) -> Result<std::result::Result<FeatureState, Refusal>> {
    set_dnd_in(&FeatureContext::of(server)?, user, on).await
}

pub async fn set_dnd_in(
    ctx: &FeatureContext<'_>,
    user: &str,
    on: Option<bool>,
) -> Result<std::result::Result<FeatureState, Refusal>> {
    let db = ctx.db;
    let Some(model) = find_extension(db, user).await? else {
        return Ok(Err(Refusal::NotAnExtension));
    };
    let on = on.unwrap_or(!model.do_not_disturb);
    let mut active: extension::ActiveModel = model.into();
    active.do_not_disturb = Set(on);
    active.updated_at = Set(chrono::Utc::now());
    let model = active.update(db).await?;
    ctx.presence.apply_dnd_flag(user, on).await;
    changed(ctx, user);
    Ok(Ok(FeatureState::from_model(&model)))
}

/// Turn forwarding of `kind` on (`Some(target)`) or off (`None`). Off only
/// clears the forwarding when `kind` is the active one.
pub async fn set_forward(
    server: &SipServerInner,
    cfg: &FeatureCodesConfig,
    user: &str,
    kind: ForwardKind,
    target: Option<&str>,
) -> Result<std::result::Result<FeatureState, Refusal>> {
    set_forward_in(&FeatureContext::of(server)?, cfg, user, kind, target).await
}

pub async fn set_forward_in(
    ctx: &FeatureContext<'_>,
    cfg: &FeatureCodesConfig,
    user: &str,
    kind: ForwardKind,
    target: Option<&str>,
) -> Result<std::result::Result<FeatureState, Refusal>> {
    let db = ctx.db;
    let Some(model) = find_extension(db, user).await? else {
        return Ok(Err(Refusal::NotAnExtension));
    };
    let current = FeatureState::from_model(&model);
    let mut active: extension::ActiveModel = model.into();
    match target {
        Some(target) => {
            if target == user || !valid_target(target) {
                return Ok(Err(Refusal::TargetNotAllowed));
            }
            if !cfg.allow_external_forwarding && find_extension(db, target).await?.is_none() {
                return Ok(Err(Refusal::TargetNotAllowed));
            }
            active.call_forwarding_mode = Set(Some(kind.mode().to_string()));
            active.call_forwarding_destination = Set(Some(target.to_string()));
        }
        None => {
            if current.forward_to(kind).is_none() {
                // Nothing to clear; resend the state anyway, so a key that
                // is out of step with the PBX falls back.
                ctx.presence.feature_events().notify_changed(user);
                return Ok(Ok(current));
            }
            active.call_forwarding_mode = Set(Some("none".to_string()));
        }
    }
    active.updated_at = Set(chrono::Utc::now());
    let model = active.update(db).await?;
    changed(ctx, user);
    Ok(Ok(FeatureState::from_model(&model)))
}

/// Store the ring time before no-answer forwarding (feature-key sync sends
/// it as a ring count).
pub async fn set_no_answer_timeout(server: &SipServerInner, user: &str, secs: i32) -> Result<()> {
    let ctx = FeatureContext::of(server)?;
    let db = ctx.db;
    let Some(model) = find_extension(db, user).await? else {
        return Ok(());
    };
    if model.call_forwarding_timeout == Some(secs) {
        return Ok(());
    }
    let mut active: extension::ActiveModel = model.into();
    active.call_forwarding_timeout = Set(Some(secs));
    active.updated_at = Set(chrono::Utc::now());
    active.update(db).await?;
    ctx.users.invalidate(user);
    Ok(())
}

/// DND (`dnd`: the new value) or forwarding of `user` was changed in the
/// database by someone else (REST API, console): show DND in presence right
/// away (BLF keys, `dnd_action`), drop the cached SIP user and tell phones
/// that sync their feature keys.
pub async fn stored_state_changed(
    server: &SipServerInner,
    user: &str,
    dnd: Option<bool>,
    forwarding_changed: bool,
) {
    if dnd.is_none() && !forwarding_changed {
        return;
    }
    if let Some(on) = dnd {
        server.presence_manager.apply_dnd_flag(user, on).await;
    }
    server.user_backend.invalidate(user);
    server
        .presence_manager
        .feature_events()
        .notify_changed(user);
}

/// After a change: drop the cached SIP user (routing reads forwarding from
/// it) and tell phones that sync their feature keys.
fn changed(ctx: &FeatureContext<'_>, user: &str) {
    ctx.users.invalidate(user);
    ctx.presence.feature_events().notify_changed(user);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> FeatureCodesConfig {
        FeatureCodesConfig {
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn disabled_codes_match_nothing() {
        let off = FeatureCodesConfig::default();
        assert_eq!(parse(&off, "*78"), None);
    }

    #[test]
    fn dnd_codes() {
        assert_eq!(parse(&cfg(), "*78"), Some(FeatureRequest::Dnd(Some(true))));
        assert_eq!(parse(&cfg(), "*79"), Some(FeatureRequest::Dnd(Some(false))));
        assert_eq!(parse(&cfg(), "*76"), Some(FeatureRequest::Dnd(None)));
        assert_eq!(parse(&cfg(), "1001"), None);
        assert_eq!(parse(&cfg(), "*7"), None);
    }

    #[test]
    fn forwarding_codes_take_the_target_with_or_without_separator() {
        let c = cfg();
        assert_eq!(
            parse(&c, "*721002"),
            Some(FeatureRequest::ForwardOn(
                ForwardKind::Always,
                "1002".to_string()
            ))
        );
        assert_eq!(
            parse(&c, "*90*+4930123"),
            Some(FeatureRequest::ForwardOn(
                ForwardKind::Busy,
                "+4930123".to_string()
            ))
        );
        assert_eq!(
            parse(&c, "*521003"),
            Some(FeatureRequest::ForwardOn(
                ForwardKind::NoAnswer,
                "1003".to_string()
            ))
        );
        assert_eq!(
            parse(&c, "*73"),
            Some(FeatureRequest::ForwardOff(ForwardKind::Always))
        );
        assert_eq!(parse(&c, "*72"), Some(FeatureRequest::Incomplete));
        assert_eq!(parse(&c, "*72*"), Some(FeatureRequest::Incomplete));
        assert_eq!(parse(&c, "*72abc"), Some(FeatureRequest::Incomplete));
    }

    #[test]
    fn longer_codes_win_over_shorter_prefixes() {
        let c = FeatureCodesConfig {
            enabled: true,
            forward_always_on: "*7".to_string(),
            forward_busy_on: "*72".to_string(),
            ..Default::default()
        };
        assert_eq!(
            parse(&c, "*721002"),
            Some(FeatureRequest::ForwardOn(
                ForwardKind::Busy,
                "1002".to_string()
            ))
        );
    }

    #[test]
    fn empty_codes_are_disabled() {
        let c = FeatureCodesConfig {
            enabled: true,
            dnd_toggle: String::new(),
            forward_no_answer_on: String::new(),
            ..Default::default()
        };
        assert_eq!(parse(&c, ""), None);
        assert_eq!(parse(&c, "1002"), None);
    }

    #[test]
    fn percent_encoded_stars_are_decoded() {
        assert_eq!(decode_dialed("%2A78"), "*78");
        assert_eq!(decode_dialed("%2a72%2A1002"), "*72*1002");
        assert_eq!(
            parse(&cfg(), &decode_dialed("%2A79")),
            Some(FeatureRequest::Dnd(Some(false)))
        );
    }

    #[test]
    fn targets_are_keypad_numbers() {
        assert!(valid_target("1002"));
        assert!(valid_target("+491701234567"));
        assert!(!valid_target(""));
        assert!(!valid_target("+"));
        assert!(!valid_target("sip:evil@example.com"));
        assert!(!valid_target(&"1".repeat(33)));
    }

    mod db {
        use super::super::*;
        use crate::proxy::cluster_event::EventSource;
        use crate::proxy::presence::{PresenceState, PresenceStatus};
        use crate::proxy::user::MemoryUserBackend;
        use sea_orm::{ActiveModelTrait, Database};
        use sea_orm_migration::{MigrationTrait, SchemaManager};

        async fn setup() -> (
            sea_orm::DatabaseConnection,
            PresenceManager,
            MemoryUserBackend,
        ) {
            let db = Database::connect("sqlite::memory:").await.unwrap();
            extension::Migration
                .up(&SchemaManager::new(&db))
                .await
                .unwrap();
            for ext in ["1001", "1002"] {
                extension::ActiveModel {
                    extension: Set(ext.to_string()),
                    ..Default::default()
                }
                .insert(&db)
                .await
                .unwrap();
            }
            (db, PresenceManager::new(None), MemoryUserBackend::new(None))
        }

        fn cfg() -> FeatureCodesConfig {
            FeatureCodesConfig {
                enabled: true,
                ..Default::default()
            }
        }

        #[tokio::test]
        async fn dnd_is_stored_and_projected_into_presence() {
            let (db, presence, users) = setup().await;
            let ctx = FeatureContext {
                db: &db,
                presence: &presence,
                users: &users,
            };
            presence
                .update_state(
                    "1001",
                    PresenceState {
                        status: PresenceStatus::Idle,
                        ..Default::default()
                    },
                    &EventSource::Local,
                )
                .await;
            let state = set_dnd_in(&ctx, "1001", Some(true)).await.unwrap().unwrap();
            assert!(state.dnd);
            assert_eq!(presence.get_state("1001").status, PresenceStatus::Dnd);
            // Toggle switches it back off.
            let state = set_dnd_in(&ctx, "1001", None).await.unwrap().unwrap();
            assert!(!state.dnd);
            assert_eq!(presence.get_state("1001").status, PresenceStatus::Idle);
        }

        #[tokio::test]
        async fn dnd_of_an_offline_phone_only_changes_the_flag() {
            let (db, presence, users) = setup().await;
            let ctx = FeatureContext {
                db: &db,
                presence: &presence,
                users: &users,
            };
            set_dnd_in(&ctx, "1001", Some(true)).await.unwrap().unwrap();
            assert_eq!(presence.get_state("1001").status, PresenceStatus::Offline);
            assert!(load_state_in(&ctx, "1001").await.unwrap().unwrap().dnd);
        }

        #[tokio::test]
        async fn unknown_caller_is_refused() {
            let (db, presence, users) = setup().await;
            let ctx = FeatureContext {
                db: &db,
                presence: &presence,
                users: &users,
            };
            assert_eq!(
                set_dnd_in(&ctx, "9999", Some(true)).await.unwrap(),
                Err(Refusal::NotAnExtension)
            );
        }

        #[tokio::test]
        async fn forwarding_to_a_local_extension_replaces_the_previous_kind() {
            let (db, presence, users) = setup().await;
            let ctx = FeatureContext {
                db: &db,
                presence: &presence,
                users: &users,
            };
            let state = set_forward_in(&ctx, &cfg(), "1001", ForwardKind::Always, Some("1002"))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(state.forward_to(ForwardKind::Always), Some("1002"));
            let state = set_forward_in(&ctx, &cfg(), "1001", ForwardKind::Busy, Some("1002"))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(state.forward_to(ForwardKind::Always), None);
            assert_eq!(state.forward_to(ForwardKind::Busy), Some("1002"));
            // Off for a kind that is not active changes nothing.
            let state = set_forward_in(&ctx, &cfg(), "1001", ForwardKind::Always, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(state.forward_to(ForwardKind::Busy), Some("1002"));
            let state = set_forward_in(&ctx, &cfg(), "1001", ForwardKind::Busy, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(state.forward, None);
        }

        #[tokio::test]
        async fn external_and_self_targets_are_refused_by_default() {
            let (db, presence, users) = setup().await;
            let ctx = FeatureContext {
                db: &db,
                presence: &presence,
                users: &users,
            };
            for target in ["+491701234567", "1001"] {
                assert_eq!(
                    set_forward_in(&ctx, &cfg(), "1001", ForwardKind::Always, Some(target))
                        .await
                        .unwrap(),
                    Err(Refusal::TargetNotAllowed)
                );
            }
            let open = FeatureCodesConfig {
                allow_external_forwarding: true,
                ..cfg()
            };
            let state = set_forward_in(
                &ctx,
                &open,
                "1001",
                ForwardKind::Always,
                Some("+491701234567"),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(state.forward_to(ForwardKind::Always), Some("+491701234567"));
        }
    }

    #[test]
    fn mode_round_trip() {
        for kind in ForwardKind::ALL {
            assert_eq!(ForwardKind::from_mode(kind.mode()), Some(kind));
        }
        assert_eq!(ForwardKind::from_mode("none"), None);
    }
}

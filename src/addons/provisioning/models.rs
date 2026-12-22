//! Provisioned devices (`rustpbx_provisioning_devices`).

use sea_orm::entity::prelude::*;
use sea_orm_migration::prelude::*;
use sea_orm_migration::schema::{
    json, json_null, string_len, string_len_null, text_null, timestamp_with_time_zone as timestamp,
    timestamp_with_time_zone_null as timestamp_null,
};
use sea_orm_migration::sea_query::ColumnDef;
use sea_query::Expr;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "rustpbx_provisioning_devices")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = true)]
    pub id: i64,
    /// 12 lowercase hex digits, no separators.
    #[sea_orm(unique)]
    pub mac: String,
    pub vendor: String,
    pub model: Option<String>,
    pub label: Option<String>,
    /// Extension ids, one per SIP account (line 1 first).
    pub lines: Json,
    /// BLF key extension numbers; `null` = automatic. Superseded by
    /// `key_layout`; still read for devices saved before it existed.
    pub blf: Option<Json>,
    /// The device's own key layout (see [`KeySpec`]); `null` = automatic
    /// BLF keys.
    pub key_layout: Option<Json>,
    /// Device-specific settings: a template added to the generated
    /// configuration (see `vendors::apply_custom`).
    pub custom_settings: Option<String>,
    /// SHA-256 (hex) of the per-device provisioning password.
    #[serde(skip_serializing)]
    pub secret_hash: Option<String>,
    /// Until when the device may fetch without its password.
    pub armed_until: Option<DateTimeUtc>,
    pub last_fetch_at: Option<DateTimeUtc>,
    pub last_ip: Option<String>,
    pub last_user_agent: Option<String>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl Model {
    pub fn line_ids(&self) -> Vec<i64> {
        serde_json::from_value(self.lines.clone()).unwrap_or_default()
    }

    pub fn blf_numbers(&self) -> Option<Vec<String>> {
        self.blf
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// The device's own key layout; a BLF list saved before key layouts
    /// existed reads as BLF keys. `None` = automatic.
    pub fn keys(&self) -> Option<Vec<KeySpec>> {
        if let Some(layout) = &self.key_layout {
            return serde_json::from_value(layout.clone()).ok();
        }
        self.blf_numbers().map(|numbers| {
            numbers
                .into_iter()
                .map(|value| KeySpec {
                    kind: KeyKind::Blf,
                    value,
                    label: String::new(),
                })
                .collect()
        })
    }

    pub fn is_armed(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        self.armed_until.is_some_and(|until| until > now)
    }
}

/// What a programmable key does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyKind {
    /// Busy lamp field of an extension; picks up when it rings.
    Blf,
    /// Dials a number.
    SpeedDial,
    /// Do-not-disturb toggle.
    Dnd,
    /// Left unassigned.
    None,
}

/// One key of a device's own layout, in key order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeySpec {
    pub kind: KeyKind,
    /// Extension (`blf`) or number (`speed_dial`); empty otherwise.
    #[serde(default)]
    pub value: String,
    /// Shown on the phone; empty = the extension's name or the number.
    #[serde(default)]
    pub label: String,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "provisioning_devices"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Entity)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(Column::Id)
                            .big_integer()
                            .primary_key()
                            .auto_increment(),
                    )
                    .col(string_len(Column::Mac, 12).unique_key())
                    .col(string_len(Column::Vendor, 32))
                    .col(string_len_null(Column::Model, 64))
                    .col(string_len_null(Column::Label, 160))
                    .col(json(Column::Lines))
                    .col(json_null(Column::Blf))
                    .col(json_null(Column::KeyLayout))
                    .col(text_null(Column::CustomSettings))
                    .col(string_len_null(Column::SecretHash, 64))
                    .col(timestamp_null(Column::ArmedUntil))
                    .col(timestamp_null(Column::LastFetchAt))
                    .col(string_len_null(Column::LastIp, 64))
                    .col(string_len_null(Column::LastUserAgent, 255))
                    .col(timestamp(Column::CreatedAt).default(Expr::current_timestamp()))
                    .col(timestamp(Column::UpdatedAt).default(Expr::current_timestamp()))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(Entity).to_owned())
            .await
    }
}

/// Adds `key_layout` and `custom_settings` to devices created before they
/// existed.
pub struct KeyLayoutMigration;

impl MigrationName for KeyLayoutMigration {
    fn name(&self) -> &str {
        "provisioning_devices_key_layout"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for KeyLayoutMigration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // One column per statement: SQLite adds a single column at a time.
        let table = "rustpbx_provisioning_devices";
        if !manager.has_column(table, "key_layout").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Entity)
                        .add_column(json_null(Column::KeyLayout))
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_column(table, "custom_settings").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Entity)
                        .add_column(text_null(Column::CustomSettings))
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

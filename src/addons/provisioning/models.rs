//! Provisioned devices (`rustpbx_provisioning_devices`).

use sea_orm::entity::prelude::*;
use sea_orm_migration::prelude::*;
use sea_orm_migration::schema::{
    json, json_null, string_len, string_len_null, timestamp_with_time_zone as timestamp,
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
    /// BLF key extension numbers; `null` = automatic.
    pub blf: Option<Json>,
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

    pub fn is_armed(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        self.armed_until.is_some_and(|until| until > now)
    }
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

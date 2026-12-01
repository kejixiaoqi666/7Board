use super::*;
use sqlx_postgres::PgConnection;

pub(crate) const CURRENT_SCHEMA_VERSION: i64 = 21;

#[derive(Debug)]
pub(crate) enum MigrationError {
    Database(SqlxError),
    InvalidSource,
    UnsupportedVersion,
    HistoryMismatch,
    ChecksumMismatch,
    SchemaDrift,
    BaselineAdoptionRequired,
}

impl MigrationError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Database(_) => "migration_database_failed",
            Self::InvalidSource => "migration_source_invalid",
            Self::UnsupportedVersion => "migration_version_unsupported",
            Self::HistoryMismatch => "migration_history_mismatch",
            Self::ChecksumMismatch => "migration_checksum_mismatch",
            Self::SchemaDrift => "migration_schema_drift",
            Self::BaselineAdoptionRequired => "migration_baseline_adoption_required",
        }
    }
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for MigrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SqlxError> for MigrationError {
    fn from(error: SqlxError) -> Self {
        Self::Database(error)
    }
}

struct Migration {
    version: i64,
    name: &'static str,
    source: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "0001_initial",
        source: INITIAL_MIGRATION,
    },
    Migration {
        version: 2,
        name: "0002_migration_support",
        source: MIGRATION_SUPPORT,
    },
    Migration {
        version: 3,
        name: "0003_node_compat",
        source: MIGRATION_NODE_COMPAT,
    },
    Migration {
        version: 4,
        name: "0004_member_traffic_mode",
        source: MIGRATION_TRAFFIC_MODE,
    },
    Migration {
        version: 5,
        name: "0005_subscription_token_generation",
        source: MIGRATION_SUBSCRIPTION_GENERATION,
    },
    Migration {
        version: 6,
        name: "0006_tenant_isolation",
        source: MIGRATION_TENANT_ISOLATION,
    },
    Migration {
        version: 7,
        name: "0007_passport_support",
        source: MIGRATION_PASSPORT,
    },
    Migration {
        version: 8,
        name: "0008_tenant_settings",
        source: MIGRATION_TENANT_SETTINGS,
    },
    Migration {
        version: 9,
        name: "0009_content",
        source: MIGRATION_CONTENT,
    },
    Migration {
        version: 10,
        name: "0010_tickets",
        source: MIGRATION_TICKETS,
    },
    Migration {
        version: 11,
        name: "0011_auth_attempts",
        source: MIGRATION_AUTH_ATTEMPTS,
    },
    Migration {
        version: 12,
        name: "0012_commerce_core",
        source: MIGRATION_COMMERCE_CORE,
    },
    Migration {
        version: 13,
        name: "0013_payments",
        source: MIGRATION_PAYMENTS,
    },
    Migration {
        version: 14,
        name: "0014_invite_commission",
        source: MIGRATION_INVITE_COMMISSION,
    },
    Migration {
        version: 15,
        name: "0015_gift_cards",
        source: MIGRATION_GIFT_CARDS,
    },
    Migration {
        version: 16,
        name: "0016_admin_console_gaps",
        source: MIGRATION_ADMIN_USER_PROFILE,
    },
    Migration {
        version: 17,
        name: "0017_node_machine_admin",
        source: include_str!("../../deploy/postgres/migrations/0017_node_machine_admin.sql"),
    },
    // 0018 is branch A's file, carried verbatim (same checksum) so versions stay contiguous.
    Migration {
        version: 18,
        name: "0018_a_system",
        source: include_str!("../../deploy/postgres/migrations/0018_a_system.sql"),
    },
    Migration {
        version: 19,
        name: "0019_b_ops",
        source: include_str!("../../deploy/postgres/migrations/0019_b_ops.sql"),
    },
    Migration {
        version: 20,
        name: "0020_c_user",
        source: include_str!("../../deploy/postgres/migrations/0020_c_user.sql"),
    },
    Migration {
        version: 21,
        name: "0021_payment_reconcile",
        source: include_str!("../../deploy/postgres/migrations/0021_payment_reconcile.sql"),
    },
];

fn checksum(migration: &Migration) -> Vec<u8> {
    Sha256::digest(migration.source.as_bytes()).to_vec()
}

fn transaction_body(source: &str) -> Result<&str, MigrationError> {
    // Historical files retain their original checksums and transaction wrappers;
    // the runner owns one transaction for DDL and its migration receipt.
    let start = source
        .lines()
        .find(|line| line.trim() == "BEGIN;")
        .and_then(|_| source.find("BEGIN;"))
        .ok_or(MigrationError::InvalidSource)?;
    let prefix = &source[..start];
    if prefix
        .lines()
        .any(|line| !line.trim().is_empty() && !line.trim().starts_with("--"))
    {
        return Err(MigrationError::InvalidSource);
    }
    source[start + "BEGIN;".len()..]
        .trim()
        .strip_suffix("COMMIT;")
        .map(str::trim)
        .ok_or(MigrationError::InvalidSource)
}

fn quoted_identifier(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

async fn set_schema(connection: &mut PgConnection, schema: &str) -> Result<(), MigrationError> {
    db_query("SELECT set_config('search_path', $1, true)")
        .bind(quoted_identifier(schema))
        .execute(connection)
        .await?;
    Ok(())
}

async fn schema_shape(connection: &mut PgConnection) -> Result<Vec<u8>, MigrationError> {
    let schema: String = db_query("SELECT current_schema() AS name")
        .fetch_one(&mut *connection)
        .await?
        .try_get("name")?;
    let rows = db_query(
        "SELECT definition FROM ( \
         SELECT concat_ws(':','relation',c.relname,c.relkind,c.relrowsecurity,c.relforcerowsecurity) AS definition \
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace \
         WHERE n.nspname=current_schema() AND c.relkind IN ('r','p','v','m') AND c.relname <> 'schema_migrations' \
         UNION ALL \
         SELECT concat_ws(':','column',c.relname,a.attnum,a.attname,format_type(a.atttypid,a.atttypmod),a.attnotnull, \
                          a.attidentity,a.attgenerated,pg_get_expr(d.adbin,d.adrelid)) \
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace \
         JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped \
         LEFT JOIN pg_attrdef d ON d.adrelid=c.oid AND d.adnum=a.attnum \
         WHERE n.nspname=current_schema() AND c.relkind IN ('r','p','v','m') AND c.relname <> 'schema_migrations' \
         UNION ALL \
         SELECT concat_ws(':','constraint',c.relname,k.conname,pg_get_constraintdef(k.oid),k.convalidated,k.condeferrable,k.condeferred) \
         FROM pg_constraint k JOIN pg_class c ON c.oid=k.conrelid JOIN pg_namespace n ON n.oid=c.relnamespace \
         WHERE n.nspname=current_schema() AND c.relname <> 'schema_migrations' \
         UNION ALL \
         SELECT concat_ws(':','index',t.relname,c.relname,pg_get_indexdef(i.indexrelid),i.indisvalid,i.indisready) \
         FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid JOIN pg_class t ON t.oid=i.indrelid \
         JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=current_schema() AND t.relname <> 'schema_migrations' \
         UNION ALL \
         SELECT concat_ws(':','trigger',c.relname,t.tgname,pg_get_triggerdef(t.oid),t.tgenabled) \
         FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace \
         WHERE n.nspname=current_schema() AND NOT t.tgisinternal AND c.relname <> 'schema_migrations' \
         UNION ALL \
         SELECT concat_ws(':','function',p.proname,pg_get_functiondef(p.oid)) \
         FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace \
         WHERE n.nspname=current_schema() AND p.prokind IN ('f','p') \
         UNION ALL \
         SELECT concat_ws(':','sequence',c.relname,s.seqtypid::regtype,s.seqstart,s.seqincrement,s.seqmax,s.seqmin,s.seqcache,s.seqcycle) \
         FROM pg_sequence s JOIN pg_class c ON c.oid=s.seqrelid JOIN pg_namespace n ON n.oid=c.relnamespace \
         WHERE n.nspname=current_schema() \
         ) entries ORDER BY definition",
    ).fetch_all(connection).await?;
    let mut digest = Sha256::new();
    for row in rows {
        let definition: String = row.try_get("definition")?;
        let normalized = definition
            .replace(&(quoted_identifier(&schema) + "."), "")
            .replace(&(schema.clone() + "."), "");
        digest.update(normalized.as_bytes());
        digest.update(b"\n");
    }
    Ok(digest.finalize().to_vec())
}

async fn history_version(connection: &mut PgConnection) -> Result<i64, MigrationError> {
    let rows = db_query("SELECT version,name,checksum FROM schema_migrations ORDER BY version")
        .fetch_all(connection)
        .await?;
    if rows.len() > MIGRATIONS.len() {
        return Err(MigrationError::UnsupportedVersion);
    }
    for (row, migration) in rows.iter().zip(MIGRATIONS) {
        if row.try_get::<i64, _>("version")? != migration.version
            || row.try_get::<String, _>("name")? != migration.name
        {
            return Err(MigrationError::HistoryMismatch);
        }
        if row.try_get::<Vec<u8>, _>("checksum")? != checksum(migration) {
            return Err(MigrationError::ChecksumMismatch);
        }
    }
    Ok(rows.len() as i64)
}

async fn record(
    connection: &mut PgConnection,
    migration: &Migration,
    origin: &str,
    shape: Vec<u8>,
) -> Result<(), MigrationError> {
    db_query("INSERT INTO schema_migrations(version,name,checksum,origin,schema_sha256) VALUES($1,$2,$3,$4,$5)")
        .bind(migration.version).bind(migration.name).bind(checksum(migration))
        .bind(origin).bind(shape).execute(connection).await?;
    Ok(())
}

async fn adopt_baseline(
    connection: &mut PgConnection,
    schema: &str,
    version: i64,
) -> Result<(), MigrationError> {
    if !(1..=CURRENT_SCHEMA_VERSION).contains(&version) {
        return Err(MigrationError::UnsupportedVersion);
    }
    let actual = schema_shape(connection).await?;
    let shadow = format!("sevenboard_baseline_{}", Uuid::new_v4().simple());
    db_query(&format!("CREATE SCHEMA {}", quoted_identifier(&shadow)))
        .execute(&mut *connection)
        .await?;
    set_schema(connection, &shadow).await?;
    let mut shapes = Vec::new();
    for migration in MIGRATIONS.iter().take(version as usize) {
        raw_sql(transaction_body(migration.source)?)
            .execute(&mut *connection)
            .await?;
        shapes.push(schema_shape(connection).await?);
    }
    set_schema(connection, schema).await?;
    if shapes.last() != Some(&actual) {
        return Err(MigrationError::SchemaDrift);
    }
    db_query(&format!(
        "DROP SCHEMA {} CASCADE",
        quoted_identifier(&shadow)
    ))
    .execute(&mut *connection)
    .await?;
    for (migration, shape) in MIGRATIONS.iter().zip(shapes) {
        record(connection, migration, "adopted", shape).await?;
    }
    Ok(())
}

pub(crate) async fn run_migrations(
    pool: &PgPool,
    allow_baseline_adoption: bool,
) -> Result<(), MigrationError> {
    let mut tx = pool.begin().await?;
    db_query("SELECT set_config('lock_timeout','15000',true),set_config('statement_timeout','60000',true)")
        .execute(&mut *tx).await?;
    let schema: String = db_query("SELECT current_schema() AS name")
        .fetch_one(&mut *tx)
        .await?
        .try_get("name")?;
    if schema.starts_with("pg_") || schema == "information_schema" {
        return Err(MigrationError::UnsupportedVersion);
    }
    db_query("SELECT pg_advisory_xact_lock(hashtextextended(current_database() || ':' || current_schema(), 719004))")
        .execute(&mut *tx).await?;
    let exists: bool = db_query("SELECT EXISTS(SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace \
        WHERE n.nspname=current_schema() AND c.relname='app_settings' AND c.relkind='r') AS present")
        .fetch_one(&mut *tx).await?.try_get("present")?;
    db_query(
        "CREATE TABLE IF NOT EXISTS schema_migrations( \
        version bigint PRIMARY KEY CHECK(version>0), name text NOT NULL UNIQUE, \
        checksum bytea NOT NULL CHECK(octet_length(checksum)=32), \
        origin text NOT NULL CHECK(origin IN ('applied','adopted')), \
        schema_sha256 bytea NOT NULL CHECK(octet_length(schema_sha256)=32), \
        applied_at timestamptz NOT NULL DEFAULT now())",
    )
    .execute(&mut *tx)
    .await?;
    let mut version = history_version(&mut tx).await?;
    if version == 0 && exists {
        if !allow_baseline_adoption {
            return Err(MigrationError::BaselineAdoptionRequired);
        }
        let row = db_query(
            "SELECT (value->>'version')::bigint AS version FROM app_settings WHERE key='schema'",
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(MigrationError::HistoryMismatch)?;
        version = row.try_get("version")?;
        adopt_baseline(&mut tx, &schema, version).await?;
    } else if version == 0 {
        let count: i64 = db_query(
            "SELECT count(*) AS n FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace \
            WHERE n.nspname=current_schema() AND c.relkind IN ('r','p','v','m','S') \
              AND c.relname NOT IN ('schema_migrations')",
        )
        .fetch_one(&mut *tx)
        .await?
        .try_get("n")?;
        if count != 0 {
            return Err(MigrationError::SchemaDrift);
        }
    } else {
        let expected: Vec<u8> =
            db_query("SELECT schema_sha256 FROM schema_migrations WHERE version=$1")
                .bind(version)
                .fetch_one(&mut *tx)
                .await?
                .try_get("schema_sha256")?;
        if schema_shape(&mut tx).await? != expected {
            return Err(MigrationError::SchemaDrift);
        }
    }
    for migration in MIGRATIONS.iter().skip(version as usize) {
        raw_sql(transaction_body(migration.source)?)
            .execute(&mut *tx)
            .await?;
        let shape = schema_shape(&mut tx).await?;
        record(&mut tx, migration, "applied", shape).await?;
    }
    let marker: i64 = db_query(
        "SELECT (value->>'version')::bigint AS version FROM app_settings WHERE key='schema'",
    )
    .fetch_one(&mut *tx)
    .await?
    .try_get("version")?;
    if marker != CURRENT_SCHEMA_VERSION {
        return Err(MigrationError::UnsupportedVersion);
    }
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn validate_migration_history(pool: &PgPool) -> Result<i64, MigrationError> {
    let mut connection = pool.acquire().await?;
    history_version(&mut connection).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_contiguous_and_only_outer_transaction_is_removed() {
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            assert_eq!(migration.version, index as i64 + 1);
            let body = transaction_body(migration.source).unwrap();
            assert!(!body.starts_with("BEGIN;"));
            assert!(!body.ends_with("COMMIT;"));
            assert_eq!(checksum(migration).len(), 32);
        }
        assert!(transaction_body("SELECT 1; BEGIN; SELECT 2; COMMIT;").is_err());
        assert!(transaction_body("BEGIN; SELECT 1;").is_err());
        assert!(
            transaction_body(INITIAL_MIGRATION)
                .unwrap()
                .contains("BEGIN\n    NEW.updated_at")
        );
    }

    #[test]
    fn identifiers_are_quoted_and_failure_codes_do_not_expose_database_details() {
        assert_eq!(quoted_identifier("a\"b"), "\"a\"\"b\"");
        let error =
            MigrationError::Database(SqlxError::Protocol("private-connection-detail".into()));
        assert_eq!(error.to_string(), "migration_database_failed");
    }
}

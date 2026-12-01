use super::*;
use axum::body::to_bytes;
use std::collections::BTreeMap;

struct Fixture {
    pool: PgPool,
    state: AppState,
    logical: [Uuid; 2],
    member: [Uuid; 2],
    users: [Uuid; 3],
}

impl Fixture {
    async fn batch(
        &self,
        member: usize,
        epoch: Uuid,
        sequence: i64,
        id: Uuid,
        rows: &[(usize, u64, u64)],
    ) -> Response {
        traffic_batch(
            State(self.state.clone()),
            Json(TrafficBatchRequest {
                batch_id: Some(id),
                logical_id: self.logical[member],
                member_id: self.member[member],
                member_key: Some(format!("local-fixture-{member}")),
                node_epoch: epoch,
                first_sequence: sequence,
                last_sequence: Some(sequence),
                records: rows
                    .iter()
                    .map(|(user, up, down)| TrafficRecordRequest {
                        user_id: self.users[*user],
                        bytes_up: *up,
                        bytes_down: *down,
                    })
                    .collect(),
            }),
        )
        .await
    }

    async fn compat(
        &self,
        member: usize,
        epoch: Uuid,
        sequence: i64,
        id: Uuid,
        rows: &[(i64, u64, u64)],
    ) -> Response {
        legacy_traffic_batch(
            State(self.state.clone()),
            Json(LegacyTrafficBatchRequest {
                token: format!("local-fixture-{member}"),
                node_id: member as i64 + 700,
                machine_id: Some(member as i64 + 800),
                node_epoch: epoch,
                batch_id: id,
                sequence,
                records: rows
                    .iter()
                    .map(|(user, up, down)| LegacyTrafficRecord {
                        user_id: *user,
                        bytes_up: *up,
                        bytes_down: *down,
                    })
                    .collect(),
            }),
        )
        .await
    }

    async fn counts(&self) -> (i64, i64, i64) {
        let row = db_query(
            "SELECT (SELECT count(*)::bigint FROM traffic_batches) AS batches, \
            (SELECT count(*)::bigint FROM traffic_ledger_entries) AS ledger, \
            (SELECT sum(traffic_used_bytes)::bigint FROM users) AS bytes",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap();
        (row.get("batches"), row.get("ledger"), row.get("bytes"))
    }

    fn auth(&self, member: usize) -> LegacyNodeAuth {
        LegacyNodeAuth {
            token: Some(format!("local-fixture-{member}")),
            node_id: Some(member as i64 + 700),
            machine_id: Some(member as i64 + 800),
            node_type: None,
        }
    }
}

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an explicit loopback-only SEVENBOARD_TEST_DATABASE_URL and disposable sevenboard_test database"]
async fn postgres_metering_transactions_and_member_boundaries() {
    let url = env::var("SEVENBOARD_TEST_DATABASE_URL").expect("explicit test URL required");
    let parsed = url::Url::parse(&url).unwrap();
    assert!(matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    assert!(parsed.path().starts_with("/sevenboard_test"));
    assert!(parsed.query().is_none());
    let schema = format!("metering_{}", Uuid::new_v4().simple());
    let admin = connect_pool(&url, 1).await.unwrap();
    db_query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = url
        .parse::<sqlx_postgres::PgConnectOptions>()
        .unwrap()
        .options([
            ("search_path", schema.as_str()),
            ("sevenboard.tenant_id", DEFAULT_TENANT_ID),
            ("statement_timeout", "15000"),
            ("lock_timeout", "10000"),
        ]);
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .unwrap();
    apply_initial_migration(&pool).await.unwrap();
    apply_initial_migration(&pool).await.unwrap();
    let state = AppState {
        pool: Some(pool.clone()),
        build_id: "local-postgres-regression".into(),
        db_error: None,
        migration_applied: true,
    };
    assert_eq!(state.schema_state().await.version, CURRENT_SCHEMA_VERSION);
    assert_eq!(readyz(State(state.clone())).await.status(), StatusCode::OK);
    let f = Fixture {
        pool,
        state,
        logical: [Uuid::new_v4(), Uuid::new_v4()],
        member: [Uuid::new_v4(), Uuid::new_v4()],
        users: [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()],
    };
    for (index, user) in f.users.iter().enumerate() {
        // XBoard hands a user to nodes only while u + d < transfer_enable.
        db_query("INSERT INTO users(id,email,email_normalized,password_hash,compat_user_id,traffic_limit_bytes) VALUES($1,$2,$2,'fixture-not-a-password',$3,1073741824)")
            .bind(user).bind(format!("fixture-{index}@example.invalid")).bind(index as i64 + 100)
            .execute(&f.pool).await.unwrap();
        db_query("INSERT INTO node_user_credentials(user_id,credential_uuid) VALUES($1,$1)")
            .bind(user)
            .execute(&f.pool)
            .await
            .unwrap();
    }
    for index in 0..2 {
        db_query("INSERT INTO logical_nodes(id,name,node_kind,compat_node_id) VALUES($1,'test-only','shadowsocks',$2)")
            .bind(f.logical[index]).bind(index as i64 + 700).execute(&f.pool).await.unwrap();
        db_query("INSERT INTO node_members(id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status,compat_machine_id) \
            VALUES($1,$2,$3,'127.0.0.1',19000,$4,'pending',$5)")
            .bind(f.member[index]).bind(f.logical[index]).bind(format!("local-fixture-{index}"))
            .bind(Sha256::digest(format!("local-fixture-{index}").as_bytes()).to_vec())
            .bind(index as i64 + 800).execute(&f.pool).await.unwrap();
        for user in &f.users[..2] {
            db_query("INSERT INTO node_user_bindings(logical_node_id,user_id) VALUES($1,$2)")
                .bind(f.logical[index])
                .bind(user)
                .execute(&f.pool)
                .await
                .unwrap();
        }
    }
    // Database-level wire contract: the plans table stores bytes/second while
    // the 7Node user payload stores decimal Mbps.  A 10,000,000 B/s plan must
    // be emitted as 80 Mbps, not as the raw database value.
    let speed_plan = Uuid::new_v4();
    db_query(
        "INSERT INTO plans (id,slug,name,interval_days,speed_limit_bps) \
         VALUES ($1,'speed-contract','speed contract',30,10000000)",
    )
    .bind(speed_plan)
    .execute(&f.pool)
    .await
    .unwrap();
    db_query(
        "INSERT INTO subscriptions (id,user_id,plan_id,status,starts_at,ends_at) \
         VALUES ($1,$2,$3,'active',now() - interval '1 hour',now() + interval '1 hour')",
    )
    .bind(Uuid::new_v4())
    .bind(f.users[0])
    .bind(speed_plan)
    .execute(&f.pool)
    .await
    .unwrap();
    let users_wire = legacy_users(&f.pool, f.logical[0]).await.unwrap();
    let users_wire = users_wire["users"].as_array().unwrap();
    assert_eq!(
        users_wire
            .iter()
            .find(|user| user["id"] == 100)
            .and_then(|user| user["speed_limit"].as_i64()),
        Some(80)
    );

    let epoch = Uuid::new_v4();
    assert_eq!(
        f.batch(0, epoch, 1, Uuid::new_v4(), &[(0, 2, 3)])
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    db_query("UPDATE node_members SET traffic_mode='batch_v1'")
        .execute(&f.pool)
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let first = f.compat(0, epoch, 1, id, &[(100, 2, 3)]).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(body(first).await["duplicate"], false);
    assert_eq!(f.counts().await, (1, 1, 5));
    let duplicate = f.compat(0, epoch, 1, id, &[(100, 2, 3)]).await;
    assert_eq!(duplicate.status(), StatusCode::OK);
    assert_eq!(body(duplicate).await["batch_id"], id.to_string());
    assert_eq!(
        f.compat(0, epoch, 1, id, &[(100, 2, 4)]).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.compat(0, epoch, 1, Uuid::new_v4(), &[(100, 2, 3)])
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(f.counts().await, (1, 1, 5));
    assert_eq!(
        f.compat(0, epoch, 2, Uuid::new_v4(), &[(100, 2, 3)])
            .await
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(f.counts().await, (2, 2, 10));
    let id = Uuid::new_v4();
    let (a, b) = tokio::join!(
        f.compat(0, epoch, 3, id, &[(101, 4, 6)]),
        f.compat(0, epoch, 3, id, &[(101, 4, 6)])
    );
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 201]);
    assert_eq!(f.counts().await, (3, 3, 20));
    assert_eq!(
        f.batch(0, epoch, 4, Uuid::new_v4(), &[(2, 1, 1)])
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let rejected_id = Uuid::new_v4();
    let rejected = f
        .compat(0, epoch, 4, rejected_id, &[(100, 1, 1), (102, 1, 1)])
        .await;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let rejected = body(rejected).await;
    assert_eq!(rejected["applied"], false);
    assert_eq!(rejected["batch_id"], rejected_id.to_string());
    assert_eq!(rejected["node_epoch"], epoch.to_string());
    assert_eq!(rejected["sequence"], 4);
    assert_eq!(f.counts().await, (3, 3, 20));
    let mut bad_key = TrafficBatchRequest {
        batch_id: Some(Uuid::new_v4()),
        logical_id: f.logical[0],
        member_id: f.member[0],
        member_key: Some("local-fixture-1".into()),
        node_epoch: epoch,
        first_sequence: 4,
        last_sequence: Some(4),
        records: vec![TrafficRecordRequest {
            user_id: f.users[0],
            bytes_up: 1,
            bytes_down: 1,
        }],
    };
    assert_eq!(
        traffic_batch(State(f.state.clone()), Json(bad_key))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    bad_key = TrafficBatchRequest {
        batch_id: Some(Uuid::new_v4()),
        logical_id: f.logical[0],
        member_id: f.member[0],
        member_key: None,
        node_epoch: epoch,
        first_sequence: 4,
        last_sequence: Some(4),
        records: vec![],
    };
    assert_eq!(
        traffic_batch(State(f.state.clone()), Json(bad_key))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    // Failure after the first ledger row must roll back the entire batch.
    db_query("UPDATE users SET traffic_used_bytes=$2, traffic_up_bytes=$2, traffic_down_bytes=0 WHERE id=$1")
        .bind(f.users[1])
        .bind(i64::MAX)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.batch(0, epoch, 4, Uuid::new_v4(), &[(0, 1, 1), (1, 1, 0)])
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        db_query("SELECT count(*)::bigint AS n FROM traffic_batches")
            .fetch_one(&f.pool)
            .await
            .unwrap()
            .get::<i64, _>("n"),
        3
    );
    assert_eq!(
        db_query("SELECT traffic_used_bytes AS n FROM users WHERE id=$1")
            .bind(f.users[0])
            .fetch_one(&f.pool)
            .await
            .unwrap()
            .get::<i64, _>("n"),
        10
    );
    db_query("UPDATE users SET traffic_used_bytes=10, traffic_up_bytes=10, traffic_down_bytes=0 WHERE id=$1")
        .bind(f.users[1])
        .execute(&f.pool)
        .await
        .unwrap();
    // Different members and opposite client record orders must not deadlock.
    let concurrent = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(
            f.compat(0, epoch, 5, Uuid::new_v4(), &[(101, 1, 1), (100, 1, 1)]),
            f.batch(1, epoch, 5, Uuid::new_v4(), &[(0, 1, 1), (1, 1, 1)])
        )
    })
    .await
    .unwrap();
    assert_eq!(concurrent.0.status(), StatusCode::CREATED);
    assert_eq!(concurrent.1.status(), StatusCode::CREATED);
    // Old traffic must be rejected after the server-side mode switch.
    let old = persist_legacy_report(
        &f.pool,
        f.auth(0),
        &BTreeMap::from([("100".into(), [2, 3])]),
        &BTreeMap::new(),
        &BTreeMap::new(),
        false,
        None,
    )
    .await;
    assert_eq!(old, Err("traffic_mode_conflict"));
    db_query("UPDATE node_members SET traffic_mode='legacy' WHERE id=$1")
        .bind(f.member[0])
        .execute(&f.pool)
        .await
        .unwrap();
    // 旧协议没有批次号，相同内容的两个周期必须分别产生明细和累计量。
    let totals = || async {
        db_query("SELECT u.compat_user_id, u.traffic_up_bytes, u.traffic_down_bytes, u.traffic_used_bytes, count(s.id)::bigint AS samples, coalesce(sum(s.bytes_up),0)::bigint AS sample_up, coalesce(sum(s.bytes_down),0)::bigint AS sample_down FROM users AS u LEFT JOIN legacy_traffic_samples AS s ON s.user_id=u.id WHERE u.tenant_id=sevenboard_tenant_or_null() AND u.compat_user_id IN (100,101) GROUP BY u.id ORDER BY u.compat_user_id")
            .fetch_all(&f.pool).await.unwrap().into_iter().map(|r| ["traffic_up_bytes","traffic_down_bytes","traffic_used_bytes","samples","sample_up","sample_down"].map(|k| r.get::<i64,_>(k))).collect::<Vec<_>>()
    };
    let initial = totals().await;
    assert_eq!(initial.len(), 2);
    let delta = BTreeMap::from([("100".into(), [2, 3]), ("101".into(), [7, 11])]);
    for _ in 0..2 {
        persist_legacy_report(
            &f.pool,
            f.auth(0),
            &delta,
            &BTreeMap::new(),
            &BTreeMap::new(),
            false,
            None,
        )
        .await
        .unwrap();
    }
    let after = totals().await;
    for (i, expected) in [[4, 6, 10, 2, 4, 6], [14, 22, 36, 2, 14, 22]]
        .iter()
        .enumerate()
    {
        assert_eq!(
            std::array::from_fn::<_, 6, _>(|j| after[i][j] - initial[i][j]),
            *expected
        );
    }
    let mut invalid = delta.clone();
    invalid.insert("999".into(), [1, 1]);
    assert_eq!(
        persist_legacy_report(
            &f.pool,
            f.auth(0),
            &invalid,
            &BTreeMap::new(),
            &BTreeMap::new(),
            false,
            None
        )
        .await,
        Err("report_user_unknown")
    );
    assert_eq!(totals().await, after);
    let alive = BTreeMap::from([("100".into(), vec!["192.0.2.10".into()])]);
    persist_legacy_report(
        &f.pool,
        f.auth(0),
        &BTreeMap::new(),
        &alive,
        &BTreeMap::new(),
        true,
        None,
    )
    .await
    .unwrap();
    persist_legacy_report(
        &f.pool,
        f.auth(0),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        false,
        Some(json!({"cpu":0.4,"mem":{"total":100,"used":50}})),
    )
    .await
    .unwrap();
    assert_eq!(
        db_query("SELECT count(*)::bigint AS n FROM online_sessions")
            .fetch_one(&f.pool)
            .await
            .unwrap()
            .get::<i64, _>("n"),
        1
    );
    let before = f.counts().await;
    assert!(
        persist_legacy_report(
            &f.pool,
            f.auth(0),
            &BTreeMap::from([("100".into(), [2, 3]), ("999".into(), [1, 1])]),
            &BTreeMap::new(),
            &BTreeMap::new(),
            true,
            None
        )
        .await
        .is_err()
    );
    assert_eq!(f.counts().await, before);
    assert_eq!(
        db_query("SELECT count(*)::bigint AS n FROM online_sessions")
            .fetch_one(&f.pool)
            .await
            .unwrap()
            .get::<i64, _>("n"),
        1
    );
    db_query("UPDATE logical_nodes SET enabled=false WHERE id=$1")
        .bind(f.logical[0])
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(legacy_member(&f.pool, &f.auth(0)).await.is_err());
    assert!(
        persist_legacy_report(
            &f.pool,
            f.auth(0),
            &BTreeMap::new(),
            &alive,
            &BTreeMap::new(),
            true,
            None
        )
        .await
        .is_err()
    );
    db_query("UPDATE users SET status=0 WHERE id=$1")
        .bind(f.users[0])
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        f.batch(1, epoch, 6, Uuid::new_v4(), &[(0, 1, 1)])
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    db_query("UPDATE logical_nodes SET enabled=true WHERE id=$1")
        .bind(f.logical[0])
        .execute(&f.pool)
        .await
        .unwrap();
    db_query("UPDATE users SET status=1, metadata='{\"device_limit\":5}'::jsonb")
        .execute(&f.pool)
        .await
        .unwrap();
    persist_legacy_report(
        &f.pool,
        f.auth(1),
        &BTreeMap::new(),
        &BTreeMap::from([
            (
                "100".into(),
                vec![
                    "192.0.2.10:8080".into(),
                    "192.0.2.11".into(),
                    "192.0.2.11".into(),
                ],
            ),
            ("102".into(), vec!["192.0.2.12".into()]),
        ]),
        &BTreeMap::new(),
        true,
        None,
    )
    .await
    .unwrap();
    let alive_wire = legacy_alivelist(State(f.state.clone()), Query(f.auth(0))).await;
    assert_eq!(alive_wire.status(), StatusCode::OK);
    let alive_wire = body(alive_wire).await;
    assert_eq!(alive_wire["alive"]["100"], 2);
    assert!(alive_wire["alive"].get("102").is_none());
    db_query(
        "UPDATE online_sessions SET expires_at=now() - interval '1 second' WHERE node_member_id=$1",
    )
    .bind(f.member[1])
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        body(legacy_alivelist(State(f.state.clone()), Query(f.auth(0))).await).await["alive"]["100"],
        1
    );

    let hash_only = db_query("SELECT count(*)::bigint AS n FROM traffic_batches WHERE payload::text LIKE '%local-fixture%'")
        .fetch_one(&f.pool).await.unwrap().get::<i64,_>("n");
    assert_eq!(hash_only, 0);
    f.pool.close().await;
    db_query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

async fn scoped_pool(url: &str, schema: &str) -> PgPool {
    let options = url
        .parse::<sqlx_postgres::PgConnectOptions>()
        .unwrap()
        .options([
            ("search_path", schema),
            ("sevenboard.tenant_id", DEFAULT_TENANT_ID),
            ("statement_timeout", "30000"),
            ("lock_timeout", "10000"),
        ]);
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an explicit loopback-only SEVENBOARD_TEST_DATABASE_URL and disposable sevenboard_test database"]
async fn postgres_migration_ledger_detects_tamper_drift_and_adopts_verified_baseline() {
    use super::migrations::{MigrationError, run_migrations, validate_migration_history};
    let url = env::var("SEVENBOARD_TEST_DATABASE_URL").expect("explicit test URL required");
    let parsed = url::Url::parse(&url).unwrap();
    assert!(matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    assert!(parsed.path().starts_with("/sevenboard_test") && parsed.query().is_none());
    let admin = connect_pool(&url, 1).await.unwrap();
    let new_schema = format!("mig_new_{}", Uuid::new_v4().simple());
    let old_schema = format!("mig_old_{}", Uuid::new_v4().simple());
    let drift_schema = format!("mig_drift_{}", Uuid::new_v4().simple());
    for schema in [&new_schema, &old_schema, &drift_schema] {
        db_query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
    }

    // Fresh install, idempotent re-run, concurrent runners.
    let pool = scoped_pool(&url, &new_schema).await;
    let (a, b) = tokio::join!(run_migrations(&pool, false), run_migrations(&pool, false));
    a.unwrap();
    b.unwrap();
    run_migrations(&pool, false).await.unwrap();
    assert_eq!(
        validate_migration_history(&pool).await.unwrap(),
        CURRENT_SCHEMA_VERSION
    );
    let origins: i64 =
        db_query("SELECT count(*)::bigint AS n FROM schema_migrations WHERE origin='applied'")
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
    assert_eq!(origins, CURRENT_SCHEMA_VERSION);

    // A column added outside the ledger is drift and blocks start.
    db_query("ALTER TABLE users ADD COLUMN rogue integer")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        run_migrations(&pool, false).await,
        Err(MigrationError::SchemaDrift)
    ));
    db_query("ALTER TABLE users DROP COLUMN rogue")
        .execute(&pool)
        .await
        .unwrap();
    run_migrations(&pool, false).await.unwrap();

    // Tampered checksum and unknown future version are rejected.
    db_query("UPDATE schema_migrations SET checksum=decode(repeat('00',32),'hex') WHERE version=2")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        run_migrations(&pool, false).await,
        Err(MigrationError::ChecksumMismatch)
    ));
    pool.close().await;

    // Legacy schema without a ledger needs explicit adoption and exact structure.
    let legacy = scoped_pool(&url, &old_schema).await;
    for sql in [
        super::INITIAL_MIGRATION,
        super::MIGRATION_SUPPORT,
        super::MIGRATION_NODE_COMPAT,
        super::MIGRATION_TRAFFIC_MODE,
    ] {
        raw_sql(sql).execute(&legacy).await.unwrap();
    }
    assert!(matches!(
        run_migrations(&legacy, false).await,
        Err(MigrationError::BaselineAdoptionRequired)
    ));
    run_migrations(&legacy, true).await.unwrap();
    assert_eq!(
        validate_migration_history(&legacy).await.unwrap(),
        CURRENT_SCHEMA_VERSION
    );
    let adopted: i64 =
        db_query("SELECT count(*)::bigint AS n FROM schema_migrations WHERE origin='adopted'")
            .fetch_one(&legacy)
            .await
            .unwrap()
            .get("n");
    assert_eq!(adopted, 4);
    let applied_after: i64 =
        db_query("SELECT count(*)::bigint AS n FROM schema_migrations WHERE origin='applied'")
            .fetch_one(&legacy)
            .await
            .unwrap()
            .get("n");
    assert_eq!(applied_after, CURRENT_SCHEMA_VERSION - 4);
    run_migrations(&legacy, false).await.unwrap();
    legacy.close().await;

    // A legacy schema with unexpected structure is refused, not adopted.
    let drifted = scoped_pool(&url, &drift_schema).await;
    for sql in [
        super::INITIAL_MIGRATION,
        super::MIGRATION_SUPPORT,
        super::MIGRATION_NODE_COMPAT,
        super::MIGRATION_TRAFFIC_MODE,
    ] {
        raw_sql(sql).execute(&drifted).await.unwrap();
    }
    db_query("CREATE TABLE unexpected_table(id integer)")
        .execute(&drifted)
        .await
        .unwrap();
    assert!(matches!(
        run_migrations(&drifted, true).await,
        Err(MigrationError::SchemaDrift)
    ));
    drifted.close().await;

    for schema in [&new_schema, &old_schema, &drift_schema] {
        db_query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&admin)
            .await
            .unwrap();
    }
    admin.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an explicit loopback-only SEVENBOARD_TEST_DATABASE_URL and disposable sevenboard_test database"]
async fn postgres_subscription_token_is_stable_until_explicit_reset() {
    use super::subscription::subscription_token_with_key;
    let url = env::var("SEVENBOARD_TEST_DATABASE_URL").expect("explicit test URL required");
    assert!(
        url::Url::parse(&url)
            .unwrap()
            .path()
            .starts_with("/sevenboard_test")
    );
    let admin = connect_pool(&url, 1).await.unwrap();
    let schema = format!("sub_{}", Uuid::new_v4().simple());
    db_query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let pool = scoped_pool(&url, &schema).await;
    apply_initial_migration(&pool).await.unwrap();
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, name) in [(a, "a"), (b, "b")] {
        db_query("INSERT INTO users(id,email,email_normalized,password_hash) VALUES($1,$2,$2,'x')")
            .bind(id)
            .bind(format!("{name}@example.invalid"))
            .execute(&pool)
            .await
            .unwrap();
    }
    let key = b"0123456789abcdef0123456789abcdef";
    let first = subscription_token_with_key(&pool, a, false, key)
        .await
        .unwrap();
    for _ in 0..5 {
        assert_eq!(
            subscription_token_with_key(&pool, a, false, key)
                .await
                .unwrap(),
            first
        );
    }
    let lookup = |token: String| {
        let pool = pool.clone();
        async move {
            db_query("SELECT count(*)::bigint AS n FROM subscription_tokens WHERE token_hash=$1 AND revoked_at IS NULL")
                .bind(Sha256::digest(token.as_bytes()).to_vec()).fetch_one(&pool).await.unwrap().get::<i64, _>("n")
        }
    };
    assert_eq!(lookup(first.clone()).await, 1);
    let other = subscription_token_with_key(&pool, b, false, key)
        .await
        .unwrap();
    assert_ne!(other, first);
    let reset = subscription_token_with_key(&pool, a, true, key)
        .await
        .unwrap();
    assert_ne!(reset, first);
    assert_eq!(lookup(first).await, 0);
    assert_eq!(lookup(reset.clone()).await, 1);
    assert_eq!(
        subscription_token_with_key(&pool, a, false, key)
            .await
            .unwrap(),
        reset
    );
    // Different key never reproduces a link; concurrent resets leave one active row.
    assert_ne!(
        subscription_token_with_key(&pool, b, true, b"ffffffffffffffffffffffffffffffff")
            .await
            .unwrap(),
        other
    );
    let (r1, r2) = tokio::join!(
        subscription_token_with_key(&pool, a, true, key),
        subscription_token_with_key(&pool, a, true, key)
    );
    r1.unwrap();
    r2.unwrap();
    let active: i64 = db_query("SELECT count(*)::bigint AS n FROM subscription_tokens WHERE user_id=$1 AND revoked_at IS NULL")
        .bind(a).fetch_one(&pool).await.unwrap().get("n");
    assert_eq!(active, 1);
    pool.close().await;
    db_query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

async fn tenant_pool(url: &str, schema: &str, tenant: Option<Uuid>) -> PgPool {
    let mut settings = vec![("search_path".to_owned(), schema.to_owned())];
    if let Some(tenant) = tenant {
        settings.push(("sevenboard.tenant_id".to_owned(), tenant.to_string()));
    }
    let options = url
        .parse::<sqlx_postgres::PgConnectOptions>()
        .unwrap()
        .options(settings);
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires an explicit loopback-only SEVENBOARD_TEST_DATABASE_URL and disposable sevenboard_test database"]
async fn postgres_tenants_are_isolated_and_fail_closed() {
    let url = env::var("SEVENBOARD_TEST_DATABASE_URL").expect("explicit test URL required");
    assert!(
        url::Url::parse(&url)
            .unwrap()
            .path()
            .starts_with("/sevenboard_test")
    );
    let admin = connect_pool(&url, 1).await.unwrap();
    // Superusers and BYPASSRLS roles skip row security, which would void this test.
    let privileged: bool = db_query(
        "SELECT rolsuper OR rolbypassrls AS privileged FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&admin)
    .await
    .unwrap()
    .get("privileged");
    assert!(!privileged, "test role must not bypass row level security");

    let schema = format!("tenant_{}", Uuid::new_v4().simple());
    db_query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let default_tenant = Uuid::parse_str(DEFAULT_TENANT_ID).unwrap();
    let pool_a = tenant_pool(&url, &schema, Some(default_tenant)).await;
    apply_initial_migration(&pool_a).await.unwrap();
    let other_tenant = Uuid::new_v4();
    db_query("INSERT INTO tenants(id, slug) VALUES($1, 'other')")
        .bind(other_tenant)
        .execute(&pool_a)
        .await
        .unwrap();
    let pool_b = tenant_pool(&url, &schema, Some(other_tenant)).await;
    let pool_none = tenant_pool(&url, &schema, None).await;

    // Same email, plan slug, trade number and compat id coexist in two tenants.
    let (user_a, user_b) = (Uuid::new_v4(), Uuid::new_v4());
    for (pool, id) in [(&pool_a, user_a), (&pool_b, user_b)] {
        db_query("INSERT INTO users(id,email,email_normalized,password_hash,compat_user_id) VALUES($1,'same@example.invalid','same@example.invalid','x',7)")
            .bind(id).execute(pool).await.unwrap();
        db_query("INSERT INTO plans(id,slug,name,interval_days) VALUES($1,'basic','Basic',30)")
            .bind(Uuid::new_v4())
            .execute(pool)
            .await
            .unwrap();
        db_query("INSERT INTO orders(id,user_id,trade_no,amount_minor,status) VALUES($1,$2,'T-1',100,'pending')")
            .bind(Uuid::new_v4()).bind(id).execute(pool).await.unwrap();
    }
    // Duplicates inside one tenant are still rejected.
    assert!(
        db_query("INSERT INTO users(id,email,email_normalized,password_hash) VALUES($1,'same@example.invalid','same@example.invalid','x')")
            .bind(Uuid::new_v4()).execute(&pool_a).await.is_err()
    );

    // Reads and writes never cross the boundary.
    for (pool, own) in [(&pool_a, user_a), (&pool_b, user_b)] {
        let ids: Vec<Uuid> = db_query("SELECT id FROM users")
            .fetch_all(pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get("id"))
            .collect();
        assert_eq!(ids, vec![own]);
    }
    let touched = db_query("UPDATE users SET balance_minor = 999 WHERE id = $1")
        .bind(user_a)
        .execute(&pool_b)
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(touched, 0);
    let removed = db_query("DELETE FROM orders WHERE user_id = $1")
        .bind(user_a)
        .execute(&pool_b)
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(removed, 0);
    let balance: i64 = db_query("SELECT balance_minor FROM users WHERE id = $1")
        .bind(user_a)
        .fetch_one(&pool_a)
        .await
        .unwrap()
        .get("balance_minor");
    assert_eq!(balance, 0);

    // Writing a row for another tenant, rebinding a row, or pointing at another
    // tenant's parent is refused.
    assert!(
        db_query(
            "INSERT INTO plans(id,slug,name,interval_days,tenant_id) VALUES($1,'x','X',30,$2)"
        )
        .bind(Uuid::new_v4())
        .bind(default_tenant)
        .execute(&pool_b)
        .await
        .is_err()
    );
    assert!(
        db_query("UPDATE users SET tenant_id = $1 WHERE id = $2")
            .bind(other_tenant)
            .bind(user_a)
            .execute(&pool_a)
            .await
            .is_err()
    );
    assert!(
        db_query("INSERT INTO user_sessions(id,user_id,token_hash,expires_at) VALUES($1,$2,decode(repeat('ab',32),'hex'),now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(user_a).execute(&pool_b).await.is_err()
    );

    // No tenant binding: reads see nothing and writes are refused.
    let visible: i64 = db_query("SELECT count(*)::bigint AS n FROM users")
        .fetch_one(&pool_none)
        .await
        .unwrap()
        .get("n");
    assert_eq!(visible, 0);
    assert!(
        db_query("INSERT INTO users(id,email,email_normalized,password_hash) VALUES($1,'n@example.invalid','n@example.invalid','x')")
            .bind(Uuid::new_v4()).execute(&pool_none).await.is_err()
    );

    // Authorization helpers resolve sessions only inside their own tenant.
    let token = "tenant-session-token";
    let digest = Sha256::digest(token.as_bytes()).to_vec();
    db_query("INSERT INTO user_sessions(id,user_id,token_hash,expires_at) VALUES($1,$2,$3,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(user_a).bind(digest).execute(&pool_a).await.unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    assert_eq!(require_user(&headers, &pool_a).await.ok(), Some(user_a));
    assert!(require_user(&headers, &pool_b).await.is_err());
    // Disabled accounts lose existing sessions immediately.
    db_query("UPDATE users SET status = 0 WHERE id = $1")
        .bind(user_a)
        .execute(&pool_a)
        .await
        .unwrap();
    assert!(require_user(&headers, &pool_a).await.is_err());

    for pool in [pool_a, pool_b, pool_none] {
        pool.close().await;
    }
    db_query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

/// Self-service auth is deliberately separate from owner/module authorization.
mod admin_self_session_tests {
    use super::super::*;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, header::AUTHORIZATION},
        routing::{get, post},
    };
    use tower::ServiceExt;

    struct Session {
        admin_id: i64,
        session_id: Uuid,
        token: String,
    }

    async fn session(pool: &PgPool, admin_id: i64) -> Session {
        let token = Uuid::new_v4().to_string();
        let session_id = Uuid::new_v4();
        db_query(
            "INSERT INTO admin_sessions(id,admin_user_id,token_hash,expires_at,tenant_id) \
             VALUES($1,$2,$3,now()+interval '1 hour',sevenboard_tenant_or_null())",
        )
        .bind(session_id)
        .bind(admin_id)
        .bind(Sha256::digest(token.as_bytes()).to_vec())
        .execute(pool)
        .await
        .unwrap();
        Session {
            admin_id,
            session_id,
            token,
        }
    }

    async fn actor(pool: &PgPool, roles: Value) -> Session {
        let email = format!("self-service-{}@example.invalid", Uuid::new_v4());
        let id = db_query(
            "INSERT INTO admin_users(email,email_normalized,password_hash,roles,tenant_id) \
             VALUES($1,$1,'fixture-not-a-password',$2,sevenboard_tenant_or_null()) RETURNING id",
        )
        .bind(email)
        .bind(roles)
        .fetch_one(pool)
        .await
        .unwrap()
        .get(0);
        session(pool, id).await
    }

    fn app(pool: &PgPool) -> Router {
        // The production handlers and extractors run without reading runtime configuration.
        Router::new()
            .route("/api/v1/admin/me", get(admin_me))
            .route("/api/v1/admin/logout", post(admin_logout))
            .route("/config/fetch", get(xboard_admin_config_fetch))
            .route("/notice/fetch", get(xboard_admin_notice_fetch))
            .route("/server/manage/getNodes", get(xboard_admin_node_get_nodes))
            .with_state(AppState {
                pool: Some(pool.clone()),
                build_id: Arc::from("admin-self-tests"),
                db_error: None,
                migration_applied: true,
            })
    }

    async fn request(app: &Router, path: &str, token: Option<&str>) -> (StatusCode, Value) {
        let method = if path == "/api/v1/admin/logout" {
            "POST"
        } else {
            "GET"
        };
        let mut request = Request::builder().method(method).uri(path);
        if let Some(token) = token {
            request = request.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn assert_me(app: &Router, session: &Session, roles: Value) {
        let (status, body) = request(app, "/api/v1/admin/me", Some(&session.token)).await;
        assert_eq!(status, StatusCode::OK);
        let object = body.as_object().unwrap();
        assert_eq!(object.len(), 4, "unchanged top-level me contract");
        assert_eq!(body["id"], session.admin_id);
        assert_eq!(body["roles"], roles);
        assert!(
            body["email"]
                .as_str()
                .unwrap()
                .ends_with("@example.invalid")
        );
        assert!(body["display_name"].is_string());
        assert!(!body.to_string().contains(&session.token));
    }

    async fn revoked(pool: &PgPool, session: &Session) -> bool {
        db_query("SELECT revoked_at IS NOT NULL FROM admin_sessions WHERE id=$1")
            .bind(session.session_id)
            .fetch_one(pool)
            .await
            .unwrap()
            .get(0)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "explicit disposable PostgreSQL required"]
    async fn postgres_admin_self_me_logout_only_current_token() {
        let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
        let app = app(&pool);
        let roles = json!(["tickets.manage"]);
        let current = actor(&pool, roles.clone()).await;
        let sibling = session(&pool, current.admin_id).await;
        let another = actor(&pool, json!([])).await;
        assert_me(&app, &current, roles.clone()).await;
        assert_me(&app, &sibling, roles.clone()).await;
        assert_me(&app, &another, json!([])).await;
        // Knowing a valid token never lets a caller cross the tenant boundary.
        let foreign = self::app(&other);
        for path in ["/api/v1/admin/me", "/api/v1/admin/logout"] {
            assert_eq!(
                request(&foreign, path, Some(&current.token)).await.0,
                StatusCode::UNAUTHORIZED
            );
        }
        assert!(!revoked(&pool, &current).await);
        let (status, body) = request(&app, "/api/v1/admin/logout", Some(&current.token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"revoked": true}));
        assert!(revoked(&pool, &current).await);
        assert!(!revoked(&pool, &sibling).await);
        assert!(!revoked(&pool, &another).await);
        for path in ["/api/v1/admin/me", "/api/v1/admin/logout"] {
            let (status, body) = request(&app, path, Some(&current.token)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(body, json!({"error": "admin_session_invalid"}));
        }
        assert_me(&app, &sibling, roles).await;
        assert_me(&app, &another, json!([])).await;
        commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "explicit disposable PostgreSQL required"]
    async fn postgres_admin_self_auth_preserves_three_module_gates_and_owner() {
        let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
        let app = app(&pool);
        let owner = actor(&pool, json!(["owner"])).await;
        let limited = actor(&pool, json!(["tickets.manage"])).await;
        assert_me(&app, &limited, json!(["tickets.manage"])).await;
        assert_me(&app, &owner, json!(["owner"])).await;
        // These real handler gates were 403 for missing permissions before this change.
        for path in ["/config/fetch", "/notice/fetch", "/server/manage/getNodes"] {
            assert_eq!(
                request(&app, path, Some(&limited.token)).await.0,
                StatusCode::FORBIDDEN,
                "{path}"
            );
            assert_eq!(
                request(&app, path, Some(&owner.token)).await.0,
                StatusCode::OK,
                "{path}"
            );
        }
        assert!(admin_token_id(&pool, &limited.token).await.is_none());
        assert_eq!(
            admin_token_id(&pool, &owner.token).await,
            Some(owner.admin_id)
        );
        // The owner-only gate itself retains its original 401 result for non-owners.
        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", limited.token)).unwrap(),
        );
        assert_eq!(
            require_admin(&headers, &pool).await.unwrap_err().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_me(&app, &limited, json!(["tickets.manage"])).await;
        let (status, body) = request(&app, "/api/v1/admin/logout", Some(&owner.token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"revoked": true}));
        assert!(revoked(&pool, &owner).await);
        assert!(admin_token_id(&pool, &owner.token).await.is_none());
        assert_eq!(
            request(&app, "/api/v1/admin/me", Some(&owner.token))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_me(&app, &limited, json!(["tickets.manage"])).await;
        commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "explicit disposable PostgreSQL required"]
    async fn postgres_admin_self_rejects_revoked_expired_disabled_and_invalid_sessions() {
        let (admin, schema, pool, other, _) = commerce_tests::domain_env().await;
        let app = app(&pool);
        // Cover owner too: self-service must not make invalid owner sessions usable.
        for roles in [json!([]), json!(["owner"])] {
            for invalid in ["revoked", "expired", "disabled"] {
                let current = actor(&pool, roles.clone()).await;
                assert_me(&app, &current, roles.clone()).await;
                match invalid {
                    "revoked" => {
                        db_query("UPDATE admin_sessions SET revoked_at=now() WHERE id=$1")
                            .bind(current.session_id)
                            .execute(&pool)
                            .await
                            .unwrap();
                    }
                    "expired" => {
                        db_query("UPDATE admin_sessions SET expires_at=now()-interval '1 second' WHERE id=$1")
                            .bind(current.session_id).execute(&pool).await.unwrap();
                    }
                    "disabled" => {
                        db_query("UPDATE admin_users SET is_active=false WHERE id=$1")
                            .bind(current.admin_id)
                            .execute(&pool)
                            .await
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
                for path in ["/api/v1/admin/me", "/api/v1/admin/logout"] {
                    let (status, body) = request(&app, path, Some(&current.token)).await;
                    assert_eq!(status, StatusCode::UNAUTHORIZED, "{invalid}: {path}");
                    assert_eq!(body, json!({"error": "admin_session_invalid"}));
                }
                assert_eq!(revoked(&pool, &current).await, invalid == "revoked");
                assert!(admin_token_id(&pool, &current.token).await.is_none());
            }
        }
        let unknown = Uuid::new_v4().to_string();
        for token in [None, Some(unknown.as_str())] {
            for path in ["/api/v1/admin/me", "/api/v1/admin/logout"] {
                let (status, body) = request(&app, path, token).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED);
                assert_eq!(
                    body,
                    json!({"error": if token.is_none() { "admin_auth_required" } else { "admin_session_invalid" }})
                );
            }
        }
        commerce_tests::drop_env(admin, schema, vec![pool, other]).await;
    }
}

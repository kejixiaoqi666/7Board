//! Node wire end-to-end accounting against a disposable PostgreSQL.
//!
//! Drives the legacy UniProxy handlers that 7Node calls (`config`, `user`,
//! `push`) with a node, a member, a plan-backed user and real reported traffic,
//! then asserts the business outcome: per-direction counters, idempotent
//! replay, quota exhaustion removing the user from the node and admin
//! visibility. HTTP 200 alone is not accepted as evidence.
use super::commerce_tests::{domain_env, drop_env};
use super::*;
use axum::body::to_bytes;
use sha2::{Digest, Sha256};

const NODE_TOKEN: &str = "node-wire-fixture-token";

struct Seed {
    node_id: i64,
    user_compat: i64,
    user: Uuid,
}

async fn seed(pool: &PgPool, limit_bytes: i64) -> Seed {
    let logical = Uuid::new_v4();
    let member = Uuid::new_v4();
    let node_id: i64 = db_query(
        "INSERT INTO logical_nodes(tenant_id,id,name,node_kind,enabled,protocol_policy) \
         VALUES(sevenboard_tenant_or_null(),$1,'wire-mieru','mieru',true,$2) RETURNING compat_node_id",
    )
    .bind(logical)
    .bind(json!({"server_port": 46301, "transport": "TCP"}))
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0);
    db_query(
        "INSERT INTO node_members(tenant_id,id,logical_node_id,member_key,endpoint_host,endpoint_port,report_token_hash,status) \
         VALUES(sevenboard_tenant_or_null(),$1,$2,'wire-member','127.0.0.1',46301,$3,'pending')",
    )
    .bind(member)
    .bind(logical)
    .bind(Sha256::digest(NODE_TOKEN.as_bytes()).to_vec())
    .execute(pool)
    .await
    .unwrap();
    let user = Uuid::new_v4();
    let user_compat: i64 = db_query(
        "INSERT INTO users(tenant_id,id,email,email_normalized,password_hash,traffic_limit_bytes) \
         VALUES(sevenboard_tenant_or_null(),$1,'wire@example.invalid','wire@example.invalid','x',$2) RETURNING compat_user_id",
    )
    .bind(user)
    .bind(limit_bytes)
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0);
    db_query("INSERT INTO node_user_credentials(tenant_id,user_id,credential_uuid) VALUES(sevenboard_tenant_or_null(),$1,$1)")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    Seed {
        node_id,
        user_compat,
        user,
    }
}

fn state(pool: &PgPool) -> AppState {
    AppState {
        pool: Some(pool.clone()),
        build_id: Arc::from("test"),
        db_error: None,
        migration_applied: true,
    }
}

fn auth(node_id: i64) -> LegacyNodeAuth {
    LegacyNodeAuth {
        token: Some(NODE_TOKEN.into()),
        node_id: Some(node_id),
        machine_id: None,
        node_type: Some("mieru".into()),
    }
}

async fn json_body(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn users_on_node(pool: &PgPool, node_id: i64) -> Vec<i64> {
    let (status, body) = json_body(
        legacy_users_endpoint(State(state(pool)), Query(auth(node_id)), HeaderMap::new()).await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["users"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["id"].as_i64().unwrap())
        .collect()
}

async fn push(pool: &PgPool, node_id: i64, user: i64, up: i64, down: i64) -> (StatusCode, Value) {
    json_body(
        legacy_push(
            State(state(pool)),
            Query(auth(node_id)),
            Json(json!({ user.to_string(): [up, down] })),
        )
        .await,
    )
    .await
}

async fn counters(pool: &PgPool, user: Uuid) -> (i64, i64, i64) {
    let row = db_query(
        "SELECT traffic_up_bytes, traffic_down_bytes, traffic_used_bytes FROM users WHERE id=$1",
    )
    .bind(user)
    .fetch_one(pool)
    .await
    .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_node_wire_reported_traffic_is_booked_per_direction() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let s = seed(&pool, 10_000).await;

    // The node sees the user and a decodable Mieru config.
    let (status, config) = json_body(
        legacy_config(
            State(state(&pool)),
            Query(auth(s.node_id)),
            HeaderMap::new(),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert_eq!(config["protocol"], "mieru");
    assert_eq!(config["server_port"], 46301);
    assert_eq!(users_on_node(&pool, s.node_id).await, vec![s.user_compat]);

    // A real report is booked, split per direction, and keeps the
    // up + down = used invariant.
    let (status, body) = push(&pool, s.node_id, s.user_compat, 1200, 3400).await;
    assert_eq!(status, StatusCode::OK, "push rejected: {body}");
    assert_eq!(counters(&pool, s.user).await, (1200, 3400, 4600));

    // A second report accumulates.
    let (status, body) = push(&pool, s.node_id, s.user_compat, 100, 200).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(counters(&pool, s.user).await, (1300, 3600, 4900));

    // A second report with the same byte counts is new traffic, not a replay.
    let (status, body) = push(&pool, s.node_id, s.user_compat, 100, 200).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(counters(&pool, s.user).await, (1400, 3800, 5200));

    // A foreign tenant cannot see or book against this node.
    let (status, _) = push(&other, s.node_id, s.user_compat, 1, 1).await;
    assert_ne!(status, StatusCode::OK);
    assert_eq!(counters(&pool, s.user).await, (1400, 3800, 5200));

    // Exhausting the quota removes the user from the node's user list
    // (XBoard: `u + d < transfer_enable`).
    let (status, body) = push(&pool, s.node_id, s.user_compat, 4900, 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(counters(&pool, s.user).await, (6300, 3800, 10100));
    assert!(
        users_on_node(&pool, s.node_id).await.is_empty(),
        "user over quota must not be handed to the node"
    );

    drop_env(admin, schema, vec![pool, other]).await;
}

struct MachineSeed {
    machine: Uuid,
    machine_compat: i64,
    node_compat: i64,
}

async fn seed_machine_node(pool: &PgPool, token: &str, node_machine: Option<Uuid>) -> MachineSeed {
    let machine = Uuid::new_v4();
    let machine_compat: i64 = db_query(
        "INSERT INTO machines(tenant_id,id,name,secret_ref,token_hash,host) \
         VALUES(sevenboard_tenant_or_null(),$1,'wire-machine','env:SEVENBOARD_MACHINE_TEST',$2,'203.0.113.9') \
         RETURNING compat_machine_id",
    )
    .bind(machine)
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0);
    let node_compat: i64 = db_query(
        "INSERT INTO logical_nodes(tenant_id,id,name,node_kind,enabled,protocol_policy,machine_id) \
         VALUES(sevenboard_tenant_or_null(),$1,'machine-mieru','mieru',true,$2,$3) RETURNING compat_node_id",
    )
    .bind(Uuid::new_v4())
    .bind(json!({"server_port": 46302, "transport": "TCP"}))
    .bind(node_machine.unwrap_or(machine))
    .fetch_one(pool)
    .await
    .unwrap()
    .get(0);
    MachineSeed {
        machine,
        machine_compat,
        node_compat,
    }
}

fn machine_auth(token: &str, machine: i64, node: i64) -> LegacyNodeAuth {
    LegacyNodeAuth {
        token: Some(token.into()),
        node_id: Some(node),
        machine_id: Some(machine),
        node_type: None,
    }
}

async fn config_status(pool: &PgPool, auth: LegacyNodeAuth) -> StatusCode {
    legacy_config(State(state(pool)), Query(auth), HeaderMap::new())
        .await
        .status()
}

async fn derived_members(pool: &PgPool, machine: Uuid) -> Vec<(String, Vec<u8>, String, i64)> {
    db_query(
        "SELECT member_key, report_token_hash, status, compat_machine_id FROM node_members WHERE machine_id=$1 ORDER BY member_key",
    )
    .bind(machine)
    .fetch_all(pool)
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
    .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_node_wire_machine_token_authenticates_and_provisions_member() {
    const T1: &str = "machine-token-one-fixture";
    const T2: &str = "machine-token-two-fixture";
    let (admin, schema, pool, other, _) = domain_env().await;
    let a = seed_machine_node(&pool, T1, None).await;
    let b = seed_machine_node(&pool, T2, None).await;
    let key = format!("machine:{}", a.machine);
    assert!(derived_members(&pool, a.machine).await.is_empty());

    // First authentication with the machine token succeeds and creates exactly one member.
    let ok = machine_auth(T1, a.machine_compat, a.node_compat);
    assert_eq!(config_status(&pool, ok.clone()).await, StatusCode::OK);
    let rows = derived_members(&pool, a.machine).await;
    assert_eq!(
        rows,
        vec![(
            key.clone(),
            Sha256::digest(T1.as_bytes()).to_vec(),
            "pending".to_string(),
            a.machine_compat
        )]
    );
    let endpoint: (String, i32) = {
        let r = db_query("SELECT endpoint_host, endpoint_port FROM node_members WHERE machine_id=$1")
            .bind(a.machine)
            .fetch_one(&pool)
            .await
            .unwrap();
        (r.get(0), r.get(1))
    };
    assert_eq!(endpoint, ("203.0.113.9".to_string(), 46302));

    // Repeated and concurrent first-use stay idempotent.
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let (p, auth) = (pool.clone(), ok.clone());
        tasks.push(tokio::spawn(async move { config_status(&p, auth).await }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(derived_members(&pool, a.machine).await.len(), 1);

    // Handshake and machine/nodes work from the machine token alone.
    let (status, body) = json_body(
        legacy_machine_nodes(
            State(state(&pool)),
            Json(json!({"token": T1, "machine_id": a.machine_compat})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["nodes"][0]["id"], a.node_compat);

    // Negative cases: every one is a 401 and creates no member.
    for (label, bad) in [
        ("wrong token", machine_auth("not-the-token", a.machine_compat, a.node_compat)),
        ("token of another machine", machine_auth(T2, a.machine_compat, a.node_compat)),
        ("node of another machine", machine_auth(T1, a.machine_compat, b.node_compat)),
        ("machine id of another machine", machine_auth(T1, b.machine_compat, a.node_compat)),
        ("unknown machine", machine_auth(T1, 9_999_999, a.node_compat)),
    ] {
        assert_eq!(config_status(&pool, bad).await, StatusCode::UNAUTHORIZED, "{label}");
    }
    assert!(derived_members(&pool, b.machine).await.is_empty());
    let (status, _) = json_body(
        legacy_machine_nodes(
            State(state(&pool)),
            Json(json!({"token": "not-the-token", "machine_id": a.machine_compat})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "empty list, never b's nodes");

    // A foreign tenant cannot use the token.
    assert_ne!(config_status(&other, ok.clone()).await, StatusCode::OK);

    // Rotation revokes the old token at once and the new one takes over the same member.
    let rotated = format!("{T1}-rotated");
    db_query("UPDATE machines SET token_hash=$2 WHERE id=$1")
        .bind(a.machine)
        .bind(Sha256::digest(rotated.as_bytes()).to_vec())
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(config_status(&pool, ok.clone()).await, StatusCode::UNAUTHORIZED);
    let fresh = machine_auth(&rotated, a.machine_compat, a.node_compat);
    assert_eq!(config_status(&pool, fresh.clone()).await, StatusCode::OK);
    let rows = derived_members(&pool, a.machine).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, Sha256::digest(rotated.as_bytes()).to_vec());

    // Deactivating the machine revokes an already-provisioned member.
    db_query("UPDATE machines SET is_active=false WHERE id=$1")
        .bind(a.machine)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(config_status(&pool, fresh.clone()).await, StatusCode::UNAUTHORIZED);
    db_query("UPDATE machines SET is_active=true WHERE id=$1")
        .bind(a.machine)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(config_status(&pool, fresh.clone()).await, StatusCode::OK);

    // Reassigning the node to another machine, or detaching it, revokes the old machine.
    db_query("UPDATE logical_nodes SET machine_id=$2 WHERE compat_node_id=$1")
        .bind(a.node_compat)
        .bind(b.machine)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(config_status(&pool, fresh.clone()).await, StatusCode::UNAUTHORIZED);
    db_query("UPDATE logical_nodes SET machine_id=NULL WHERE compat_node_id=$1")
        .bind(a.node_compat)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(config_status(&pool, fresh.clone()).await, StatusCode::UNAUTHORIZED);
    db_query("UPDATE logical_nodes SET machine_id=$2 WHERE compat_node_id=$1")
        .bind(a.node_compat)
        .bind(a.machine)
        .execute(&pool)
        .await
        .unwrap();

    // A disabled node or an admin-disabled member stays rejected.
    db_query("UPDATE node_members SET status='disabled' WHERE machine_id=$1")
        .bind(a.machine)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(config_status(&pool, fresh.clone()).await, StatusCode::UNAUTHORIZED);
    db_query("UPDATE node_members SET status='pending' WHERE machine_id=$1")
        .bind(a.machine)
        .execute(&pool)
        .await
        .unwrap();
    db_query("UPDATE logical_nodes SET enabled=false WHERE compat_node_id=$1")
        .bind(a.node_compat)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(config_status(&pool, fresh).await, StatusCode::UNAUTHORIZED);

    drop_env(admin, schema, vec![pool, other]).await;
}

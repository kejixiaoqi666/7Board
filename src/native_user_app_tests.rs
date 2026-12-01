//! User-side parity endpoints against a disposable PostgreSQL.
//!
//! Proves business outcomes in the database: subscription link stability (SCOPE §4 P4 4.2),
//! resetSecurity revocation, quick login / mail link / token2Login single use, sendEmailVerify
//! storing only a keyed digest and queueing mail locally, ticket withdraw, telegram not-configured,
//! client app endpoints and tenant isolation. No real mail or external service is contacted.
use super::commerce_tests::{domain_env, drop_env, seed_user};
use super::*;
use axum::body::{Bytes, to_bytes};
use sha2::{Digest, Sha256};

fn state(pool: &PgPool) -> AppState {
    AppState {
        pool: Some(pool.clone()),
        build_id: Arc::from("test"),
        db_error: None,
        migration_applied: true,
    }
}

async fn login(pool: &PgPool, user: Uuid) -> HeaderMap {
    let token = format!("user-app-{}", Uuid::new_v4().simple());
    db_query(
        "INSERT INTO user_sessions(id,user_id,token_hash,expires_at) VALUES($1,$2,$3,now()+interval '1 hour')",
    )
    .bind(Uuid::new_v4())
    .bind(user)
    .bind(Sha256::digest(token.as_bytes()).to_vec())
    .execute(pool)
    .await
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    headers.insert(CONTENT_TYPE, "application/json".parse().unwrap());
    headers
}

fn json_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, "application/json".parse().unwrap());
    headers
}

async fn read(response: Response) -> (StatusCode, Value, String) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        text,
    )
}

fn token_of(url: &str) -> String {
    url.split("token=").nth(1).unwrap().to_owned()
}

async fn subscribe(pool: &PgPool, token: &str) -> StatusCode {
    client_subscribe(
        State(state(pool)),
        HeaderMap::new(),
        Query(ClientSubscribeQuery {
            token: Some(token.to_owned()),
            target: Some("raw".to_owned()),
            types: None,
            filter: None,
            flag: None,
        }),
    )
    .await
    .status()
}

async fn view(pool: &PgPool, headers: &HeaderMap) -> String {
    let (status, body, _) =
        read(xboard_dashboard_subscribe(State(state(pool)), headers.clone()).await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["data"]["subscribe_url"].as_str().unwrap().to_owned()
}

async fn activate(pool: &PgPool, user: Uuid) {
    db_query("UPDATE users SET expires_at=now()+interval '30 days', traffic_limit_bytes=1073741824 WHERE id=$1")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_user_app_subscribe_link_is_stable_until_reset_security() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 0).await;
    activate(&pool, user).await;
    db_query("INSERT INTO node_user_credentials(user_id,credential_uuid) VALUES($1,$2)")
        .bind(user)
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();
    let headers = login(&pool, user).await;

    // Repeated views (dashboard + knowledge/getSubscribe path) return the same link and the
    // old link keeps working after each re-view.
    let first = view(&pool, &headers).await;
    let token = token_of(&first);
    for _ in 0..3 {
        assert_eq!(view(&pool, &headers).await, first);
        assert_eq!(subscribe(&pool, &token).await, StatusCode::OK);
    }
    let (status, _, _) = read(user_get_subscribe(State(state(&pool)), headers.clone()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(subscribe(&pool, &token).await, StatusCode::OK);
    let live: i64 = db_query(
        "SELECT count(*)::bigint FROM subscription_tokens WHERE user_id=$1 AND revoked_at IS NULL",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap()
    .get(0);
    assert_eq!(live, 1, "viewing must not mint new generations");
    // Plaintext link token never stored: only its SHA-256 digest is.
    let stored: Vec<u8> = db_query(
        "SELECT token_hash FROM subscription_tokens WHERE user_id=$1 AND revoked_at IS NULL",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap()
    .get(0);
    assert_eq!(stored, Sha256::digest(token.as_bytes()).to_vec());
    assert_ne!(stored, token.as_bytes());

    // Explicit reset rotates link and node credential together.
    let credential_before: Uuid =
        db_query("SELECT credential_uuid FROM node_user_credentials WHERE user_id=$1")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
    let (status, reset, _) =
        read(xboard_reset_security(State(state(&pool)), headers.clone()).await).await;
    assert_eq!(status, StatusCode::OK, "{reset}");
    let new_token = token_of(reset["data"].as_str().unwrap());
    assert_ne!(new_token, token);
    assert_eq!(subscribe(&pool, &token).await, StatusCode::UNAUTHORIZED);
    assert_eq!(subscribe(&pool, &new_token).await, StatusCode::OK);
    assert_eq!(token_of(&view(&pool, &headers).await), new_token);
    let credential_after: Uuid =
        db_query("SELECT credential_uuid FROM node_user_credentials WHERE user_id=$1")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
    assert_ne!(credential_before, credential_after);

    // Another tenant cannot resolve this tenant's link.
    assert_eq!(
        subscribe(&other, &new_token).await,
        StatusCode::UNAUTHORIZED
    );
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_user_app_quick_login_mail_link_token2login_are_single_use() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 0).await;
    let email = format!("{user}@example.invalid");
    let headers = login(&pool, user).await;

    // user/getQuickLoginUrl (session header) and passport variant (auth_data in body).
    let (status, body, _) = read(
        passport_get_quick_login_url(
            State(state(&pool)),
            headers.clone(),
            Bytes::from(json!({"redirect": "order"}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = body["data"].as_str().unwrap().to_owned();
    assert!(
        url.contains("#/login?verify=") && url.ends_with("redirect=order"),
        "{url}"
    );
    let verify = url
        .split("verify=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();
    let auth = headers[AUTHORIZATION].to_str().unwrap().to_owned();
    let (status, _, _) = read(
        passport_get_quick_login_url(
            State(state(&pool)),
            json_headers(),
            Bytes::from(json!({"auth_data": auth}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = read(
        passport_get_quick_login_url(State(state(&pool)), json_headers(), Bytes::from("{}")).await,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let stored: i64 = db_query(
        "SELECT count(*)::bigint FROM login_tokens WHERE user_id=$1 AND kind='quick_login'",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap()
    .get(0);
    assert_eq!(stored, 2);

    // token2Login: another tenant cannot burn it; first use logs in, replay fails.
    let token2 = |pool: &PgPool, verify: &str| {
        let pool = pool.clone();
        let verify = verify.to_owned();
        async move {
            read(
                passport_token2_login(
                    State(state(&pool)),
                    Query(serde_json::from_value(json!({"verify": verify})).unwrap()),
                )
                .await,
            )
            .await
        }
    };
    assert_eq!(token2(&other, &verify).await.0, StatusCode::BAD_REQUEST);
    let (status, session, _) = token2(&pool, &verify).await;
    assert_eq!(status, StatusCode::OK, "{session}");
    assert!(
        session["data"]["auth_data"]
            .as_str()
            .unwrap()
            .starts_with("Bearer ")
    );
    assert_eq!(token2(&pool, &verify).await.0, StatusCode::BAD_REQUEST);
    // ?token= only redirects to the theme's verify route.
    let response = passport_token2_login(
        State(state(&pool)),
        Query(serde_json::from_value(json!({"token": "abc123", "redirect": "plan"})).unwrap()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FOUND);
    let location = response.headers()["location"].to_str().unwrap();
    assert!(
        location.ends_with("/#/login?verify=abc123&redirect=plan"),
        "{location}"
    );

    // loginWithMailLink: 404 when disabled; when enabled queues a local outbox row with a link
    // whose token logs in once. Unknown addresses get the same success and no mail.
    let mail = |email: String| {
        let pool = pool.clone();
        async move {
            read(
                passport_login_with_mail_link(
                    State(state(&pool)),
                    json_headers(),
                    Bytes::from(json!({"email": email}).to_string()),
                )
                .await,
            )
            .await
            .0
        }
    };
    assert_eq!(mail(email.clone()).await, StatusCode::NOT_FOUND);
    db_query("INSERT INTO tenant_settings(key,value) VALUES('passport.login_with_mail_link_enable','1'::jsonb)")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(mail(email.clone()).await, StatusCode::OK);
    assert_eq!(mail(email.clone()).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(mail("nobody@example.invalid".into()).await, StatusCode::OK);
    let rows = db_query("SELECT recipient, variables FROM mail_outbox WHERE template='mailLogin'")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<String, _>("recipient"), email);
    let link = rows[0].get::<Value, _>("variables")["link"]
        .as_str()
        .unwrap()
        .to_owned();
    let mail_verify = link
        .split("verify=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(token2(&pool, &mail_verify).await.0, StatusCode::OK);
    assert_eq!(token2(&pool, &mail_verify).await.0, StatusCode::BAD_REQUEST);
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_user_app_send_email_verify_registers_with_code_and_counts_invite_pv() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let email = format!("verify-{}@example.invalid", Uuid::new_v4().simple());
    let send = |pool: &PgPool| {
        let pool = pool.clone();
        let email = email.clone();
        async move {
            read(
                passport_send_email_verify(
                    State(state(&pool)),
                    json_headers(),
                    Bytes::from(json!({"email": email}).to_string()),
                )
                .await,
            )
            .await
            .0
        }
    };
    assert_eq!(send(&pool).await, StatusCode::OK);
    assert_eq!(send(&pool).await, StatusCode::BAD_REQUEST, "resend window");
    let row =
        db_query("SELECT variables FROM mail_outbox WHERE recipient=$1 AND template='verify'")
            .bind(&email)
            .fetch_one(&pool)
            .await
            .unwrap();
    let code = row.get::<Value, _>("variables")["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let digest: Vec<u8> =
        db_query("SELECT code_digest FROM email_verification_codes WHERE email_normalized=$1")
            .bind(&email)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
    assert_ne!(digest, code.as_bytes(), "code stored only as keyed digest");
    db_query("INSERT INTO tenant_settings(key,value) VALUES('passport.email_verify','1'::jsonb)")
        .execute(&pool)
        .await
        .unwrap();
    let register = |code: &str| {
        let pool = pool.clone();
        let body =
            json!({"email": email, "password": "isolated-test-password", "email_code": code});
        async move {
            read(
                passport_register(
                    State(state(&pool)),
                    json_headers(),
                    Bytes::from(body.to_string()),
                )
                .await,
            )
            .await
            .0
        }
    };
    let wrong = if code == "123456" { "654321" } else { "123456" };
    assert_eq!(register(wrong).await, StatusCode::BAD_REQUEST);
    assert_eq!(register(&code).await, StatusCode::OK);
    assert_eq!(
        register(&code).await,
        StatusCode::BAD_REQUEST,
        "code is single use"
    );
    let created: i64 = db_query("SELECT count(*)::bigint FROM users WHERE email_normalized=$1")
        .bind(&email)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(created, 1);

    // comm/pv increments only the matching code in the caller's tenant.
    let inviter = seed_user(&pool, 0).await;
    db_query("INSERT INTO invite_codes(user_id,code) VALUES($1,'PVCODE01')")
        .bind(inviter)
        .execute(&pool)
        .await
        .unwrap();
    for target in [&pool, &pool, &other] {
        let (status, _, _) = read(
            passport_pv(
                State(state(target)),
                json_headers(),
                Bytes::from(json!({"invite_code": "PVCODE01"}).to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let pv: i32 = db_query("SELECT pv FROM invite_codes WHERE code='PVCODE01'")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(pv, 2);
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_user_app_ticket_withdraw_enforces_settings_and_creates_ticket() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let poor = seed_user(&pool, 0).await;
    let rich = seed_user(&pool, 0).await;
    db_query("UPDATE users SET commission_balance_minor=20000 WHERE id=$1")
        .bind(rich)
        .execute(&pool)
        .await
        .unwrap();
    let withdraw = |headers: HeaderMap, body: Value| {
        let pool = pool.clone();
        async move {
            read(
                xboard_ticket_withdraw(State(state(&pool)), headers, Bytes::from(body.to_string()))
                    .await,
            )
            .await
        }
    };
    let ok_body = json!({"withdraw_method": "支付宝", "withdraw_account": "acct@example.invalid"});
    assert_eq!(
        withdraw(json_headers(), ok_body.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let poor_headers = login(&pool, poor).await;
    let rich_headers = login(&pool, rich).await;
    assert_eq!(
        withdraw(rich_headers.clone(), json!({"withdraw_method": "支付宝"}))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        withdraw(
            rich_headers.clone(),
            json!({"withdraw_method": "USDT", "withdraw_account": "x"})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY,
        "method not in configured whitelist"
    );
    let (status, body, _) = withdraw(poor_headers.clone(), ok_body.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    db_query("INSERT INTO tenant_settings(key,value) VALUES('invite.withdraw_close','1'::jsonb)")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        withdraw(rich_headers.clone(), ok_body.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    db_query("UPDATE tenant_settings SET value='0'::jsonb WHERE key='invite.withdraw_close'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, body, _) = withdraw(rich_headers.clone(), ok_body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ticket = db_query(
        "SELECT t.subject, t.level, t.status, m.message FROM tickets t JOIN ticket_messages m ON m.ticket_id=t.id WHERE t.user_id=$1",
    )
    .bind(rich)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ticket.get::<i16, _>("level"), 2);
    assert_eq!(ticket.get::<i16, _>("status"), 0);
    assert!(ticket.get::<String, _>("subject").contains("提现"));
    assert!(
        ticket
            .get::<String, _>("message")
            .contains("acct@example.invalid")
    );
    let balance: i64 = db_query("SELECT commission_balance_minor FROM users WHERE id=$1")
        .bind(rich)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(balance, 20000, "withdraw request does not move funds");
    // One open ticket at a time, like every user ticket.
    assert_eq!(
        withdraw(rich_headers.clone(), ok_body.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    // Admin-configured method list is honoured.
    db_query("INSERT INTO tenant_settings(key,value) VALUES('invite.withdraw_methods','[\"USDT\"]'::jsonb)")
        .execute(&pool)
        .await
        .unwrap();
    let (_, config, _) =
        read(xboard_user_comm_config(State(state(&pool)), rich_headers.clone()).await).await;
    assert_eq!(config["data"]["withdraw_methods"], json!(["USDT"]));
    assert_eq!(config["data"]["is_telegram"], 0);
    assert_eq!(config["data"]["commission_withdraw_limit"], 100);
    // Other tenant sees none of this user's tickets.
    let hidden: i64 = db_query("SELECT count(*)::bigint FROM tickets")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(hidden, 0);
    drop_env(admin, schema, vec![pool, other]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_user_app_telegram_and_client_app_endpoints() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 0).await;
    let headers = login(&pool, user).await;
    let (status, body, _) =
        read(xboard_telegram_bot_info(State(state(&pool)), headers.clone()).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["status"], "fail");
    assert!(body["message"].as_str().unwrap().contains("未配置"));
    assert_eq!(
        xboard_telegram_bot_info(State(state(&pool)), json_headers())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    let token = token_of(&view(&pool, &headers).await);
    let tq = |token: Option<&str>| {
        Query(serde_json::from_value::<ClientTokenQuery>(json!({"token": token})).unwrap())
    };
    // Inactive account: valid YAML with no proxies.
    let (status, _, yaml) =
        read(client_app_get_config(State(state(&pool)), tq(Some(&token))).await).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        yaml.contains("proxies:\n") && !yaml.contains("type: vless"),
        "{yaml}"
    );
    activate(&pool, user).await;
    let node = Uuid::new_v4();
    db_query(
        "INSERT INTO logical_nodes(id,name,node_kind,protocol_policy,enabled) VALUES($1,'HK App','vless',$2,true)",
    )
    .bind(node)
    .bind(json!({"host": "hk.example.invalid", "server_port": 8443, "network": "tcp"}))
    .execute(&pool)
    .await
    .unwrap();
    let (status, _, yaml) =
        read(client_app_get_config(State(state(&pool)), tq(Some(&token))).await).await;
    assert_eq!(status, StatusCode::OK);
    let filtered = |types: &str| {
        let pool = pool.clone();
        let token = token.clone();
        let types = types.to_owned();
        async move {
            read(
                client_subscribe(
                    State(state(&pool)),
                    HeaderMap::new(),
                    Query(ClientSubscribeQuery {
                        token: Some(token),
                        target: Some("raw".to_owned()),
                        types: Some(types),
                        filter: None,
                        flag: None,
                    }),
                )
                .await,
            )
            .await
            .2
        }
    };
    assert!(filtered("vless").await.contains("vless://"));
    assert!(
        filtered("trojan").await.is_empty(),
        "types filter drops other protocols"
    );
    // 不带 target：按 UA 或 flag 出Pandora同款格式；显式旧 target 含义不变；认不出的 UA 仍是 base64。
    let by_agent =
        |agent: &'static str, target: Option<&'static str>, flag: Option<&'static str>| {
            let pool = pool.clone();
            let token = token.clone();
            async move {
                let mut headers = HeaderMap::new();
                headers.insert("user-agent", agent.parse().unwrap());
                read(
                    client_subscribe(
                        State(state(&pool)),
                        headers,
                        Query(ClientSubscribeQuery {
                            token: Some(token),
                            target: target.map(str::to_owned),
                            types: None,
                            filter: None,
                            flag: flag.map(str::to_owned),
                        }),
                    )
                    .await,
                )
                .await
                .2
            }
        };
    let surge = by_agent("Surge iOS/2920", None, None).await;
    assert!(
        surge.contains("[Proxy Group]") && surge.contains("HK App = vless"),
        "{surge}"
    );
    let meta = by_agent("mihomo/1.19", None, None).await;
    assert!(meta.contains("proxy-groups:"), "{meta}");
    let flagged = by_agent("curl/8", None, Some("loon")).await;
    assert!(flagged.contains("HK App = VLESS"), "{flagged}");
    let legacy = by_agent("Surge iOS/2920", Some("raw"), None).await;
    assert!(legacy.starts_with("vless://"), "{legacy}");
    let fallback = by_agent("curl/8", None, None).await;
    assert!(
        !fallback.is_empty() && !fallback.contains("[Proxy]") && !fallback.contains("vless://"),
        "{fallback}"
    );
    assert!(
        yaml.contains("HK App") && yaml.contains("hk.example.invalid"),
        "{yaml}"
    );
    assert_eq!(
        client_app_get_config(State(state(&pool)), tq(None))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client_app_get_config(State(state(&other)), tq(Some(&token)))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    db_query("INSERT INTO tenant_settings(key,value) VALUES('app.windows_version','\"1.2.3\"'::jsonb),('app.windows_download_url','\"https://dl.example.invalid/w.exe\"'::jsonb)")
        .execute(&pool)
        .await
        .unwrap();
    let (status, body, _) =
        read(client_app_get_version(State(state(&pool)), HeaderMap::new(), tq(Some(&token))).await)
            .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["windows_version"], "1.2.3");
    assert_eq!(body["data"]["android_version"], "");
    let mut ua = HeaderMap::new();
    ua.insert(USER_AGENT, "tidalab/4.0.0 Win64".parse().unwrap());
    let (_, body, _) =
        read(client_app_get_version(State(state(&pool)), ua, tq(Some(&token))).await).await;
    assert_eq!(
        body["data"],
        json!({"version": "1.2.3", "download_url": "https://dl.example.invalid/w.exe"})
    );
    assert_eq!(
        client_app_get_version(State(state(&pool)), HeaderMap::new(), tq(Some("bad")))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    drop_env(admin, schema, vec![pool, other]).await;
}

// The acceptance fixture may already contain an open support ticket. Its 400 is
// the upstream business contract, not a failure to accept ez's numeric level=0.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_user_app_ticket_save_open_closed_contract() {
    let (admin, schema, pool, other, _) = domain_env().await;
    let user = seed_user(&pool, 0).await;
    let headers = login(&pool, user).await;
    let save = |headers: HeaderMap, payload: Bytes| {
        let pool = pool.clone();
        async move { read(xboard_ticket_save(State(state(&pool)), headers, payload).await).await }
    };
    let subject = "EZ numeric zero priority";
    let message = "Inert local acceptance request.\n\nLocal diagnostic context.";
    let payload = json!({"subject": subject, "level": 0, "message": message});

    for (invalid, expected_message) in [
        (
            json!({"subject": " ", "level": 0, "message": message}),
            "工单主题不能为空",
        ),
        (
            json!({"subject": subject, "level": null, "message": message}),
            "工单等级格式有误",
        ),
        (
            json!({"subject": subject, "level": 0, "message": " "}),
            "消息不能为空",
        ),
    ] {
        let (status, body, _) = save(headers.clone(), Bytes::from(invalid.to_string())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["status"], "fail");
        assert_eq!(body["message"], expected_message);
    }
    let empty: i64 = db_query("SELECT count(*)::bigint FROM tickets WHERE user_id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(empty, 0, "validation errors must not create tickets");

    // Both ez ticket UIs serialize parseInt(default priority) as the JSON number 0.
    let (status, body, _) = save(headers.clone(), Bytes::from(payload.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "success");
    assert_eq!(body["data"], true);
    let first =
        db_query("SELECT id, subject, level, status, reply_status FROM tickets WHERE user_id=$1")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap();
    let first_id: i64 = first.get("id");
    assert_eq!(first.get::<String, _>("subject"), subject);
    assert_eq!(first.get::<i16, _>("level"), 0);
    assert_eq!(first.get::<i16, _>("status"), 0);
    assert_eq!(first.get::<i16, _>("reply_status"), 0);
    let stored_message: String =
        db_query("SELECT message FROM ticket_messages WHERE ticket_id=$1 AND user_id=$2")
            .bind(first_id)
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
    assert_eq!(stored_message, message);

    // The exact same valid body must be rejected while that ticket is open.
    let (status, body, _) = save(headers.clone(), Bytes::from(payload.to_string())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["status"], "fail");
    assert_eq!(body["message"], "存在未关闭的工单");
    assert_eq!(body["data"], Value::Null);
    let counts = db_query(
        "SELECT (SELECT count(*) FROM tickets WHERE user_id=$1)::bigint AS tickets, \
                (SELECT count(*) FROM ticket_messages WHERE user_id=$1)::bigint AS messages",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts.get::<i64, _>("tickets"), 1);
    assert_eq!(
        counts.get::<i64, _>("messages"),
        1,
        "rejected create is atomic"
    );

    let (status, body, _) = read(
        xboard_ticket_close(
            State(state(&pool)),
            headers.clone(),
            Bytes::from(json!({"id": first_id}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], true);
    let (status, body, _) = save(headers.clone(), Bytes::from(payload.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], true);
    let rows = db_query("SELECT id, status FROM tickets WHERE user_id=$1 ORDER BY id")
        .bind(user)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "closed ticket is preserved, not overwritten");
    assert_eq!(rows[0].get::<i64, _>("id"), first_id);
    assert_eq!(rows[0].get::<i16, _>("status"), 1);
    assert_eq!(rows[1].get::<i16, _>("status"), 0);
    let second_id: i64 = rows[1].get("id");

    // Form-encoded level=0 must obey the same open-ticket guard as JSON level=0.
    let mut form_headers = headers.clone();
    form_headers.insert(
        CONTENT_TYPE,
        "application/x-www-form-urlencoded; charset=UTF-8"
            .parse()
            .unwrap(),
    );
    let form = Bytes::from("subject=EZ+form&level=0&message=Inert+form+request");
    let (status, body, _) = save(form_headers.clone(), form.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["message"], "存在未关闭的工单");
    let (status, body, _) = read(
        xboard_ticket_close(
            State(state(&pool)),
            headers,
            Bytes::from(json!({"id": second_id}).to_string()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body, _) = save(form_headers, form).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"], true);
    let third =
        db_query("SELECT subject, level, status FROM tickets WHERE user_id=$1 AND status=0")
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(third.get::<String, _>("subject"), "EZ form");
    assert_eq!(third.get::<i16, _>("level"), 0);
    assert_eq!(third.get::<i16, _>("status"), 0);
    let hidden: i64 = db_query("SELECT count(*)::bigint FROM tickets WHERE user_id=$1")
        .bind(user)
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(hidden, 0, "ticket lifecycle remains tenant isolated");
    drop_env(admin, schema, vec![pool, other]).await;
}

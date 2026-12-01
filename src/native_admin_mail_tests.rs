//! Mail templates, testSendMail and setTelegramWebhook against a disposable PostgreSQL plus
//! loopback fixtures (an in-process SMTP sink and a fake Telegram Bot API). Nothing leaves 127.0.0.1.
use super::admin_notice_tests::{audit_count, body, json_body, second_admin, session, state};
use super::admin_plugin_tests::{
    http_form_request, http_request, start_server, start_server_for_tenant,
};
use super::commerce_tests::{domain_env, drop_env, seed_admin};
use super::*;
use std::sync::Mutex as StdMutex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// Accepts SMTP sessions and stores each DATA payload. Requires AUTH PLAIN with `user` and the process-local fixture secret.
async fn smtp_sink() -> (u16, Arc<StdMutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let store = Arc::new(StdMutex::new(Vec::new()));
    let out = store.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let store = store.clone();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"220 sink\r\n").await.unwrap();
                let mut authed = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    let reply: &[u8] = if line.starts_with("EHLO") {
                        b"250-sink\r\n250 AUTH PLAIN\r\n"
                    } else if let Some(token) = line.strip_prefix("AUTH PLAIN ") {
                        authed = token
                            == base64(format!("\0user\0{}", mail_fixture_secret()).as_bytes());
                        if authed { b"235 ok\r\n" } else { b"535 no\r\n" }
                    } else if line.starts_with("MAIL") || line.starts_with("RCPT") {
                        if authed {
                            b"250 ok\r\n"
                        } else {
                            b"530 auth\r\n"
                        }
                    } else if line == "DATA" {
                        w.write_all(b"354 go\r\n").await.unwrap();
                        let mut data = String::new();
                        while let Ok(Some(l)) = lines.next_line().await {
                            if l == "." {
                                break;
                            }
                            data.push_str(&l);
                            data.push('\n');
                        }
                        store.lock().unwrap().push(data);
                        b"250 queued\r\n"
                    } else if line == "QUIT" {
                        let _ = w.write_all(b"221 bye\r\n").await;
                        return;
                    } else {
                        b"502 ?\r\n"
                    };
                    w.write_all(reply).await.unwrap();
                }
            });
        }
    });
    (port, out)
}

/// Fake Telegram Bot API: records request lines, answers `{"ok":true}`.
async fn telegram_fixture() -> (u16, Arc<StdMutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let out = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            seen.lock()
                .unwrap()
                .push(head.lines().next().unwrap_or_default().to_owned());
            let body = r#"{"ok":true,"result":true}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    (port, out)
}

// No environment mutation in the multi-threaded test runtime. The gate injects a
// random value before exec; ordinary cargo test can use the suite's existing key.
fn mail_fixture_secret() -> String {
    env::var("SEVENBOARD_SUBSCRIPTION_KEY")
        .expect("mail fixtures require SEVENBOARD_SUBSCRIPTION_KEY before cargo test")
}

fn mail_fixture_secret_ref() -> &'static str {
    "env:SEVENBOARD_SUBSCRIPTION_KEY"
}

async fn outbox(pool: &PgPool) -> Vec<(String, String, String)> {
    db_query("SELECT recipient,template,status FROM mail_outbox ORDER BY created_at")
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_mail_templates_test_send_and_telegram_webhook() {
    let (admin_pool, schema, pool, other, _) = domain_env().await;
    let admin = seed_admin(&pool).await;
    let owner = session(&pool, admin, "mail-owner", json!(["owner"])).await;
    let st = state(&pool);

    // Templates: list shows five defaults, get returns default content with placeholders.
    let (status, list) =
        body(xboard_admin_mail_template_list(State(st.clone()), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["data"].as_array().unwrap().len(), 5);
    assert_eq!(list["data"][0]["customized"], false);
    let get = |name: &str| Query(MailTemplateQuery::for_name(name));
    let (_, verify) =
        body(xboard_admin_mail_template_get(State(st.clone()), owner.clone(), get("verify")).await)
            .await;
    assert!(
        verify["data"]["content"]
            .as_str()
            .unwrap()
            .contains("{{code}}")
    );
    assert_eq!(verify["data"]["required_vars"], json!(["code"]));
    let (status, _) =
        body(xboard_admin_mail_template_get(State(st.clone()), owner.clone(), get("nope")).await)
            .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Save requires the template's placeholders; valid save persists + audits; reset deletes.
    let (status, missing) = body(
        xboard_admin_mail_template_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "verify", "subject": "S", "content": "no code"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(missing["message"].as_str().unwrap().contains("{{code}}"));
    let (status, _) = body(xboard_admin_mail_template_save(State(st.clone()), owner.clone(), json_body(json!({"name": "notify", "subject": "  {{name}} 通知  ", "content": "<p>{{content}}</p><i>{{who|默认}}</i>"}))).await).await;
    assert_eq!(status, StatusCode::OK);
    let saved_subject: String = db_query("SELECT subject FROM mail_templates WHERE name='notify'")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(saved_subject, "{{name}} 通知");
    let saved: i64 = db_query("SELECT count(*)::bigint FROM mail_templates WHERE name='notify'")
        .fetch_one(&pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(saved, 1);
    assert_eq!(audit_count(&pool, "mail_template.save").await, 1);
    let (status, _) = body(
        xboard_admin_mail_template_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "verify", "subject": "验证", "content": "code={{code}}"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = body(
        xboard_admin_mail_template_reset(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "verify"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = body(
        xboard_admin_mail_template_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "remindExpire", "subject": "S", "content": "   "})),
        )
        .await,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "whitespace-only content must become empty like upstream TrimStrings"
    );
    let left: Vec<String> = db_query("SELECT name FROM mail_templates")
        .fetch_all(&pool)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(left, vec!["notify".to_owned()]);

    // Without SMTP settings sending fails cleanly and is logged as failed.
    let (status, failed) =
        body(xboard_admin_config_test_send_mail(State(st.clone()), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        failed["data"]["error"]
            .as_str()
            .unwrap()
            .contains("smtp_not_configured")
    );
    assert_eq!(outbox(&pool).await[0].2, "failed");

    // Plaintext SMTP password is refused by config/save; an environment reference is accepted.
    let (status, _) = body(
        xboard_admin_config_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"email_password": "plaintext"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (port, sink) = smtp_sink().await;
    let cfg = json!({"email_host": "127.0.0.1", "email_port": port, "email_username": "user", "email_password": mail_fixture_secret_ref(),
        "email_from_address": "noreply@example.invalid", "app_name": "七板", "app_url": "https://panel.example.invalid"});
    let (status, saved) =
        body(xboard_admin_config_save(State(st.clone()), owner.clone(), json_body(cfg)).await)
            .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, fetched) = body(
        xboard_admin_config_fetch(
            State(st.clone()),
            owner.clone(),
            Query(AdminConfigQuery {
                key: Some("email".into()),
            }),
        )
        .await,
    )
    .await;
    assert_eq!(fetched["data"]["email"]["email_port"], port);

    // testSendMail renders the customised notify template and delivers to the admin address.
    let (status, sent) =
        body(xboard_admin_config_test_send_mail(State(st.clone()), owner.clone()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sent["data"]["error"], Value::Null, "{sent}");
    assert_eq!(sent["data"]["template_name"], "db:notify");
    assert!(sent["data"].get("config").is_none());
    let mails = sink.lock().unwrap().clone();
    assert_eq!(mails.len(), 1);
    assert!(
        mails[0].contains("<p>This is 7Board test email</p><i>默认</i>"),
        "{}",
        mails[0]
    );
    assert!(mails[0].contains("To: <admin@example.invalid>"));

    // mail/template/test uses an explicit recipient and the default verify template.
    let (status, _) = body(
        xboard_admin_mail_template_test(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"name": "verify", "email": "probe@example.invalid"})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(sink.lock().unwrap()[1].contains("123456"));
    let log = outbox(&pool).await;
    assert_eq!(log.len(), 3);
    assert_eq!(
        log[2],
        (
            "probe@example.invalid".into(),
            "default:verify".into(),
            "sent".into()
        )
    );

    // setTelegramWebhook against the loopback Bot API fixture.
    let (tg_port, calls) = telegram_fixture().await;
    // SAFETY: only this test reads SEVENBOARD_TELEGRAM_API_BASE.
    unsafe {
        env::set_var(
            "SEVENBOARD_TELEGRAM_API_BASE",
            format!("http://127.0.0.1:{tg_port}"),
        )
    };
    let (status, missing_token) = body(
        xboard_admin_config_set_telegram_webhook(
            State(st.clone()),
            owner.clone(),
            json_body(json!({})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{missing_token}");
    let (status, _) = body(
        xboard_admin_config_save(
            State(st.clone()),
            owner.clone(),
            json_body(json!({"telegram_bot_token": mail_fixture_secret_ref()})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, hook) = body(
        xboard_admin_config_set_telegram_webhook(
            State(st.clone()),
            owner.clone(),
            json_body(json!({})),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{hook}");
    let url = hook["data"]["webhook_url"].as_str().unwrap();
    assert!(
        url.starts_with(
            "https://panel.example.invalid/api/v1/guest/telegram/webhook?access_token="
        )
    );
    assert!(!hook.to_string().contains(&mail_fixture_secret()));
    let seen = calls.lock().unwrap().clone();
    assert!(seen[0].starts_with(&format!("GET /bot{}/getMe", mail_fixture_secret())));
    assert!(seen[1].starts_with(&format!(
        "GET /bot{}/setWebhook?url=",
        mail_fixture_secret()
    )));
    assert_eq!(audit_count(&pool, "config.set_telegram_webhook").await, 1);
    unsafe { env::remove_var("SEVENBOARD_TELEGRAM_API_BASE") };

    // Permission and tenant isolation.
    let viewer = session(
        &pool,
        second_admin(&pool, "mail-viewer@example.invalid").await,
        "mail-viewer",
        json!(["plans.manage"]),
    )
    .await;
    let (status, _) =
        body(xboard_admin_mail_template_list(State(st.clone()), viewer.clone()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) =
        body(xboard_admin_config_test_send_mail(State(st.clone()), viewer).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other_templates: i64 = db_query("SELECT count(*)::bigint FROM mail_templates")
        .fetch_one(&other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(other_templates, 0);
    assert_eq!(sink.lock().unwrap().len(), 2);

    drop_env(admin_pool, schema, vec![pool, other]).await;
}

/// Upstream `V2/Admin/MailTemplateController::get` over real loopback HTTP: passport envelope,
/// the hardcoded default branch, the tenant-scoped override branch, `settings.manage` and tenant
/// isolation. Reading a template must never touch SMTP.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_mail_template_get_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let admin = seed_admin(&pool).await;
            let owner = session(&pool, admin, "mail-get-owner", json!(["settings.manage"])).await;
            let viewer = session(
                &pool,
                second_admin(&pool, "mail-get-viewer@example.invalid").await,
                "mail-get-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let app: String = db_query(
                "SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key='site.app_name'",
            )
            .fetch_optional(&pool)
            .await
            .unwrap()
            .and_then(|r| r.try_get::<Value, _>("value").ok())
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from("7Board"));

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // Default branch: no tenant row yet, so the upstream hardcoded template is served.
            let (status, out) =
                http_request(port, &api("mail/template/get?name=verify"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "mail/template/get default: {out}");
            let data = &out["data"];
            for key in [
                "name",
                "label",
                "required_vars",
                "optional_vars",
                "customized",
                "subject",
                "content",
            ] {
                assert!(
                    data.get(key).is_some_and(|v| !v.is_null()),
                    "missing `{key}` in {out}"
                );
            }
            assert_eq!(data["name"], "verify");
            assert_eq!(data["label"], "邮箱验证码");
            assert_eq!(data["required_vars"], json!(["code"]));
            assert_eq!(data["optional_vars"], json!(["name", "url"]));
            assert_eq!(data["customized"], false);
            assert_eq!(data["subject"], format!("{app} - 邮箱验证码"));
            assert!(
                data["content"].as_str().unwrap().contains("{{code}}"),
                "default content must keep the placeholder: {out}"
            );
            let rows: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM mail_templates WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(rows, 0, "a read must not persist a template row");

            // A template without required variables reports an empty list, not a missing key.
            let (status, no_vars) =
                http_request(port, &api("mail/template/get?name=remindExpire"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{no_vars}");
            assert_eq!(no_vars["data"]["required_vars"], json!([]));
            assert_eq!(no_vars["data"]["customized"], false);

            // Laravel's global TrimStrings middleware trims query input, so a padded name is the
            // same template.
            let (status, padded) = http_request(
                port,
                &api("mail/template/get?name=%20verify%20"),
                &owner,
                None,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "padded name must trim like upstream TrimStrings: {padded}"
            );
            assert_eq!(padded["data"]["name"], "verify");

            let (status, unknown) =
                http_request(port, &api("mail/template/get?name=nope"), &owner, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{unknown}");
            let (status, unnamed) =
                http_request(port, &api("mail/template/get"), &owner, None).await;
            assert!(!status.is_success(), "template name is required: {unnamed}");

            // `settings.manage` is required; `plans.manage` is refused without leaking content.
            let (status, denied) =
                http_request(port, &api("mail/template/get?name=verify"), &viewer, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "permission boundary: {denied}");
            assert_eq!(denied["data"], Value::Null);

            // Override branch: a tenant row replaces subject/content but keeps the catalogue meta.
            db_query(
                "INSERT INTO mail_templates(tenant_id,name,subject,content) \
                 VALUES(sevenboard_tenant_or_null(),'verify','自定义主题','code={{code}} <b>定制</b>')",
            )
            .execute(&pool)
            .await
            .unwrap();
            let (status, custom) =
                http_request(port, &api("mail/template/get?name=verify"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{custom}");
            assert_eq!(custom["data"]["customized"], true);
            assert_eq!(custom["data"]["label"], "邮箱验证码");
            assert_eq!(custom["data"]["required_vars"], json!(["code"]));
            let row = db_query(
                "SELECT subject,content FROM mail_templates \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND name='verify'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(custom["data"]["subject"], row.get::<String, _>("subject"));
            assert_eq!(custom["data"]["content"], row.get::<String, _>("content"));
            assert_eq!(custom["data"]["subject"], "自定义主题");

            // An untouched template of the same tenant still serves its default.
            let (status, a_notify) =
                http_request(port, &api("mail/template/get?name=notify"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{a_notify}");
            assert_eq!(a_notify["data"]["customized"], false);
            assert_eq!(a_notify["data"]["subject"], format!("{app} - 站点通知"));

            // No SMTP is configured and nothing was queued or sent by the reads.
            let queued: i64 = db_query("SELECT count(*)::bigint AS n FROM mail_outbox")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(queued, 0, "reading a template must not queue mail");
            let smtp: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM tenant_settings \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND key LIKE 'mail.%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(smtp, 0, "fixture must stay without SMTP settings");

            // Tenant isolation: another tenant sees neither the row nor its content.
            drop(server);
            let (other_port, other_server) =
                start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let other_owner = session(
                &other,
                seed_admin(&other).await,
                "mail-get-other",
                json!(["settings.manage"]),
            )
            .await;
            let (status, isolated) = http_request(
                other_port,
                &api("mail/template/get?name=verify"),
                &other_owner,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "cross-tenant read: {isolated}");
            assert_eq!(isolated["data"]["customized"], false);
            assert_ne!(isolated["data"]["subject"], "自定义主题");
            db_query(
                "INSERT INTO mail_templates(tenant_id,name,subject,content) \
                 VALUES(sevenboard_tenant_or_null(),'notify','B 通知','<p>{{content}}</p>')",
            )
            .execute(&other)
            .await
            .unwrap();
            let (status, b_notify) = http_request(
                other_port,
                &api("mail/template/get?name=notify"),
                &other_owner,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{b_notify}");
            assert_eq!(b_notify["data"]["customized"], true);
            assert_eq!(b_notify["data"]["subject"], "B 通知");
            drop(other_server);

            let owner_rows: i64 = db_query("SELECT count(*)::bigint AS n FROM mail_templates")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            let other_rows: i64 = db_query("SELECT count(*)::bigint AS n FROM mail_templates")
                .fetch_one(&other)
                .await
                .unwrap()
                .get("n");
            assert_eq!(owner_rows, 1);
            assert_eq!(other_rows, 1);
            let owner_subject: String = db_query(
                "SELECT subject FROM mail_templates \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND name='verify'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get(0);
            assert_eq!(owner_subject, "自定义主题");

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get(0);
            assert_eq!(schemas, 0);
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/MailTemplateController::list` over real loopback HTTP: the five-entry
/// catalogue in upstream order, `customized`/`subject`/`updated_at` sourced from the tenant row,
/// `settings.manage` and tenant isolation. Listing a template must never touch SMTP.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_mail_template_list_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "mail-list-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "mail-list-viewer@example.invalid").await,
                "mail-list-viewer",
                json!(["plans.manage"]),
            )
            .await;

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");
            let row_epoch = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT subject, floor(EXTRACT(EPOCH FROM updated_at))::bigint AS epoch \
                         FROM mail_templates \
                         WHERE tenant_id=sevenboard_tenant_or_null() AND name='notify'",
                    )
                    .fetch_one(&pool)
                    .await
                    .unwrap()
                }
            };

            // Default branch: `MailTemplate::TEMPLATES` order and labels, nothing fabricated.
            let (status, out) = http_request(port, &api("mail/template/list"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "mail/template/list: {out}");
            let list = out["data"]
                .as_array()
                .expect("list must answer an array");
            let names: Vec<&str> = list.iter().map(|v| v["name"].as_str().unwrap()).collect();
            assert_eq!(
                names,
                ["verify", "notify", "remindExpire", "remindTraffic", "mailLogin"]
            );
            let labels: Vec<&str> = list.iter().map(|v| v["label"].as_str().unwrap()).collect();
            assert_eq!(
                labels,
                ["邮箱验证码", "站点通知", "到期提醒", "流量提醒", "邮件登录"]
            );
            for item in list {
                for key in ["name", "label", "customized", "subject", "updated_at"] {
                    assert!(item.get(key).is_some(), "missing `{key}` in {item}");
                }
                assert_eq!(item["customized"], false, "{item}");
                assert_eq!(
                    item["subject"],
                    Value::Null,
                    "default branch must not fabricate a subject: {item}"
                );
                assert_eq!(
                    item["updated_at"],
                    Value::Null,
                    "default branch must not fabricate updated_at: {item}"
                );
            }
            let rows: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM mail_templates \
                 WHERE tenant_id=sevenboard_tenant_or_null()",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(rows, 0, "listing must not persist a template row");

            // `settings.manage` is required; `plans.manage` is refused without leaking rows.
            let (status, denied) =
                http_request(port, &api("mail/template/list"), &viewer, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "permission boundary: {denied}");
            assert_eq!(denied["data"], Value::Null);

            // A tenant row turns one entry customized. `updated_at` mirrors upstream
            // `$db?->updated_at?->timestamp`, i.e. unix seconds truncated (Carbon `(int)` cast),
            // so a row stamped `...:05.700` must report 1767323045 and never 1767323046.
            db_query(
                "INSERT INTO mail_templates(tenant_id,name,subject,content,updated_at) \
                 VALUES(sevenboard_tenant_or_null(),'notify','自定义通知主题','<p>{{content}}</p>', \
                        timestamptz '2026-01-02T03:04:05.700+00')",
            )
            .execute(&pool)
            .await
            .unwrap();
            let row = row_epoch(&pool).await;
            assert_eq!(row.get::<i64, _>("epoch"), 1767323045, "fixture epoch");
            let (status, custom) = http_request(port, &api("mail/template/list"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{custom}");
            let items = custom["data"].as_array().unwrap();
            assert_eq!(items.len(), 5, "a customization must not add entries: {custom}");
            let notify = items
                .iter()
                .find(|v| v["name"] == "notify")
                .expect("notify entry")
                .clone();
            assert_eq!(notify["customized"], true, "{notify}");
            assert_eq!(notify["label"], "站点通知");
            assert_eq!(notify["subject"], row.get::<String, _>("subject"));
            assert_eq!(notify["subject"], "自定义通知主题");
            assert_eq!(
                notify["updated_at"].as_i64(),
                Some(1767323045),
                "updated_at must be the truncated upstream timestamp: {notify}"
            );
            for item in items {
                if item["name"] != "notify" {
                    assert_eq!(item["customized"], false, "{item}");
                    assert_eq!(item["subject"], Value::Null, "{item}");
                    assert_eq!(item["updated_at"], Value::Null, "{item}");
                }
            }

            // `mail/template/save` rewrites the row over the same real HTTP path; the list must
            // then report the trimmed subject and the authoritative (fresh) timestamp.
            let (status, saved) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"notify","subject":"  新通知主题  ","content":"<b>{{content}}</b>"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "save: {saved}");
            assert_eq!(saved["data"], true, "{saved}");
            let after = row_epoch(&pool).await;
            assert_eq!(
                after.get::<String, _>("subject"),
                "新通知主题",
                "upstream TrimStrings"
            );
            assert!(
                after.get::<i64, _>("epoch") >= row.get::<i64, _>("epoch"),
                "updated_at must not go backwards"
            );
            let (status, saved_list) =
                http_request(port, &api("mail/template/list"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{saved_list}");
            let notify = saved_list["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["name"] == "notify")
                .expect("notify entry")
                .clone();
            assert_eq!(notify["subject"], after.get::<String, _>("subject"));
            assert_eq!(
                notify["updated_at"].as_i64(),
                Some(after.get::<i64, _>("epoch")),
                "list must report the authoritative truncated timestamp: {notify}"
            );

            // Nothing was queued or sent and no SMTP settings exist for this fixture.
            let queued: i64 = db_query("SELECT count(*)::bigint AS n FROM mail_outbox")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(queued, 0, "listing must not queue mail");
            let smtp: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM tenant_settings \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND key LIKE 'mail.%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(smtp, 0, "fixture must stay without SMTP settings");

            // Tenant isolation: B sees five untouched defaults, then only its own row.
            drop(server);
            let (b_port, b_server) =
                start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let b_owner = session(
                &other,
                seed_admin(&other).await,
                "mail-list-other",
                json!(["settings.manage"]),
            )
            .await;
            let (status, b_list) =
                http_request(b_port, &api("mail/template/list"), &b_owner, None).await;
            assert_eq!(status, StatusCode::OK, "cross-tenant list: {b_list}");
            let b_items = b_list["data"].as_array().unwrap();
            assert_eq!(b_items.len(), 5, "{b_list}");
            for item in b_items {
                assert_eq!(item["customized"], false, "tenant B leaked A: {item}");
                assert_eq!(item["subject"], Value::Null, "{item}");
                assert_eq!(item["updated_at"], Value::Null, "{item}");
            }
            db_query(
                "INSERT INTO mail_templates(tenant_id,name,subject,content) \
                 VALUES(sevenboard_tenant_or_null(),'mailLogin','B 登录','<a href=\"{{link}}\">{{link}}</a>')",
            )
            .execute(&other)
            .await
            .unwrap();
            let (status, b_own) =
                http_request(b_port, &api("mail/template/list"), &b_owner, None).await;
            assert_eq!(status, StatusCode::OK, "{b_own}");
            let b_login = b_own["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["name"] == "mailLogin")
                .expect("mailLogin entry")
                .clone();
            assert_eq!(b_login["customized"], true, "{b_login}");
            assert_eq!(b_login["subject"], "B 登录");
            assert!(b_login["updated_at"].as_i64().is_some(), "{b_login}");
            drop(b_server);

            let a_rows: i64 = db_query("SELECT count(*)::bigint AS n FROM mail_templates")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            let b_rows: i64 = db_query("SELECT count(*)::bigint AS n FROM mail_templates")
                .fetch_one(&other)
                .await
                .unwrap()
                .get("n");
            assert_eq!((a_rows, b_rows), (1, 1), "each tenant keeps its own row");

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get(0);
            assert_eq!(schemas, 0);
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/MailTemplateController::reset` over real loopback HTTP: the
/// `settings.manage` gate, deletion of only the calling tenant's customized row (list returns to
/// the default branch), `mail_template.reset` audit, 404 for an unknown or missing `name`,
/// idempotent repeats, Laravel `TrimStrings` parity on `name` and tenant isolation (another
/// tenant's row must survive). Resetting must never touch SMTP.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_mail_template_reset_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "mail-reset-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "mail-reset-viewer@example.invalid").await,
                "mail-reset-viewer",
                json!(["plans.manage"]),
            )
            .await;

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");
            let row_count = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query("SELECT count(*)::bigint AS n FROM mail_templates")
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                        .get::<i64, _>("n")
                }
            };
            let resets = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT resource_type,resource_id FROM audit_events \
                         WHERE action='mail_template.reset' ORDER BY created_at",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| (r.get::<String, _>(0), r.get::<String, _>(1)))
                    .collect::<Vec<(String, String)>>()
                }
            };
            let entry = |list: &Value, name: &str| {
                list["data"]
                    .as_array()
                    .expect("list must answer an array")
                    .iter()
                    .find(|v| v["name"] == name)
                    .unwrap_or_else(|| panic!("missing `{name}` entry in {list}"))
                    .clone()
            };
            let seed = |pool: &PgPool, name: &'static str, subject: &'static str| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "INSERT INTO mail_templates(tenant_id,name,subject,content) \
                         VALUES(sevenboard_tenant_or_null(),$1,$2,'<p>reset fixture</p>')",
                    )
                    .bind(name)
                    .bind(subject)
                    .execute(&pool)
                    .await
                    .unwrap();
                }
            };

            // A reset without a customized row is a successful no-op, exactly like upstream
            // (`MailTemplate::where(...)->first()` is null, so nothing is deleted).
            let (status, out) = http_request(
                port,
                &api("mail/template/reset"),
                &owner,
                Some(json!({"name":"verify"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "no-op reset: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(row_count(&pool).await, 0, "no-op reset must not insert");
            assert_eq!(
                resets(&pool).await,
                [("mail_template".to_owned(), "verify".to_owned())],
                "reset must be audited once"
            );

            // Two customized rows; both report customized over the list contract.
            seed(&pool, "verify", "自定义验证码").await;
            seed(&pool, "notify", "自定义通知").await;
            let (status, list) = http_request(port, &api("mail/template/list"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            for name in ["verify", "notify"] {
                assert_eq!(entry(&list, name)["customized"], true, "{name}: {list}");
            }

            // Real form-urlencoded reset (Laravel never receives JSON from the admin page).
            let (status, out) = http_form_request(
                port,
                &api("mail/template/reset"),
                &owner,
                "name=verify".to_owned(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "form reset: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(row_count(&pool).await, 1, "only `verify` may be deleted");
            let (status, list) = http_request(port, &api("mail/template/list"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            let verify = entry(&list, "verify");
            assert_eq!(verify["customized"], false, "{verify}");
            assert_eq!(verify["subject"], Value::Null, "{verify}");
            assert_eq!(verify["updated_at"], Value::Null, "{verify}");
            assert_eq!(
                entry(&list, "notify")["customized"],
                true,
                "reset must not touch other templates: {list}"
            );
            let remaining: String = db_query("SELECT name FROM mail_templates")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            assert_eq!(remaining, "notify");
            assert_eq!(resets(&pool).await.len(), 2, "second reset audited");

            // Repeating the reset is idempotent: still 200/true, nothing else disappears.
            let (status, out) = http_request(
                port,
                &api("mail/template/reset"),
                &owner,
                Some(json!({"name":"verify"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "repeat reset: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(row_count(&pool).await, 1, "{out}");
            assert_eq!(resets(&pool).await.len(), 3, "repeat reset audited");

            // Laravel's global `TrimStrings` middleware trims request input, so `" notify "`
            // must resolve to `notify` instead of answering 404.
            let (status, out) = http_request(
                port,
                &api("mail/template/reset"),
                &owner,
                Some(json!({"name":" notify "})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "TrimStrings parity: {out}");
            assert_eq!(out["data"], true, "{out}");
            assert_eq!(row_count(&pool).await, 0, "trimmed name must reset the row");
            let (status, list) = http_request(port, &api("mail/template/list"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            assert_eq!(entry(&list, "notify")["customized"], false, "{list}");
            assert_eq!(
                resets(&pool).await.last().cloned(),
                Some(("mail_template".to_owned(), "notify".to_owned())),
                "audit must record the trimmed name"
            );

            // Unknown and missing `name` answer 404 and delete nothing.
            seed(&pool, "notify", "再次自定义").await;
            let before = resets(&pool).await.len();
            let (status, out) = http_request(
                port,
                &api("mail/template/reset"),
                &owner,
                Some(json!({"name":"noSuchTemplate"})),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "unknown name: {out}");
            let (status, out) =
                http_request(port, &api("mail/template/reset"), &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "missing name (json): {out}");
            let (status, out) =
                http_form_request(port, &api("mail/template/reset"), &owner, String::new()).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "missing name (empty form): {out}"
            );
            assert_eq!(row_count(&pool).await, 1, "404 must not delete");
            assert_eq!(resets(&pool).await.len(), before, "404 must not audit");

            // `settings.manage` is required; `plans.manage` is refused and deletes nothing.
            let (status, denied) = http_request(
                port,
                &api("mail/template/reset"),
                &viewer,
                Some(json!({"name":"notify"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "permission boundary: {denied}"
            );
            assert_eq!(denied["data"], Value::Null);
            assert_eq!(row_count(&pool).await, 1, "denied reset must not delete");

            // Nothing queued or sent, and the fixture still has no SMTP settings.
            let queued: i64 = db_query("SELECT count(*)::bigint AS n FROM mail_outbox")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(queued, 0, "reset must not queue mail");
            let smtp: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM tenant_settings \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND key LIKE 'mail.%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(smtp, 0, "fixture must stay without SMTP settings");

            // Tenant isolation: B resets its own `notify`, A's row must survive untouched.
            seed(&other, "notify", "B 通知").await;
            drop(server);
            let (b_port, b_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let b_owner = session(
                &other,
                seed_admin(&other).await,
                "mail-reset-other",
                json!(["settings.manage"]),
            )
            .await;
            let (status, b_out) = http_request(
                b_port,
                &api("mail/template/reset"),
                &b_owner,
                Some(json!({"name":"notify"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "cross-tenant reset: {b_out}");
            assert_eq!(b_out["data"], true, "{b_out}");
            assert_eq!(row_count(&other).await, 0, "tenant B reset its own row");
            assert_eq!(row_count(&pool).await, 1, "tenant A row must survive");
            let a_subject: String = db_query("SELECT subject FROM mail_templates")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get(0);
            assert_eq!(a_subject, "再次自定义", "tenant A row must stay verbatim");
            assert_eq!(
                resets(&other).await,
                [("mail_template".to_owned(), "notify".to_owned())],
                "tenant B audits its own reset"
            );
            drop(b_server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get(0);
            assert_eq!(schemas, 0);
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/MailTemplateController::save` over real loopback HTTP: Laravel's global
/// `TrimStrings` middleware on name/subject/content, the tenant upsert with an authoritative
/// readback, the 422/404 boundaries that must not write, the `mail_template.save` audit,
/// `settings.manage` and tenant isolation. Saving a template never queues or sends mail.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_mail_template_save_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "mail-save-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "mail-save-viewer@example.invalid").await,
                "mail-save-viewer",
                json!(["plans.manage"]),
            )
            .await;

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");
            let rows = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT name,subject,content,floor(EXTRACT(EPOCH FROM updated_at))::bigint AS epoch \
                         FROM mail_templates WHERE tenant_id=sevenboard_tenant_or_null() ORDER BY name",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| {
                        (
                            r.get::<String, _>("name"),
                            r.get::<String, _>("subject"),
                            r.get::<String, _>("content"),
                            r.get::<i64, _>("epoch"),
                        )
                    })
                    .collect::<Vec<(String, String, String, i64)>>()
                }
            };
            let now_epoch = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query("SELECT floor(EXTRACT(EPOCH FROM now()))::bigint AS epoch")
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                        .get::<i64, _>("epoch")
                }
            };
            let saves = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT resource_type,resource_id FROM audit_events \
                         WHERE action='mail_template.save' ORDER BY created_at",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| (r.get::<String, _>(0), r.get::<String, _>(1)))
                    .collect::<Vec<(String, String)>>()
                }
            };
            let entry = |list: &Value, name: &str| {
                list["data"]
                    .as_array()
                    .expect("list must answer an array")
                    .iter()
                    .find(|v| v["name"] == name)
                    .unwrap_or_else(|| panic!("missing `{name}` entry in {list}"))
                    .clone()
            };

            // 1. `TrimStrings` on subject/content; the stored row, not the response, is
            // authoritative for the verbatim values and the truncated timestamp.
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"notify","subject":"  站点通知主题  ","content":"  <p>{{content}}</p>  "})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "save notify: {out}");
            assert_eq!(out["data"], true, "{out}");
            let first = rows(&pool).await;
            assert_eq!(first.len(), 1, "one tenant row expected: {first:?}");
            assert_eq!(first[0].0, "notify");
            assert_eq!(first[0].1, "站点通知主题", "upstream TrimStrings trims subject");
            assert_eq!(
                first[0].2, "<p>{{content}}</p>",
                "upstream TrimStrings trims content"
            );
            let now = now_epoch(&pool).await;
            assert!(
                (now - first[0].3).abs() <= 5,
                "updated_at must be a fresh truncated unix second: {} vs {}",
                first[0].3,
                now
            );
            let (status, list) = http_request(port, &api("mail/template/list"), &owner, None).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            let notify = entry(&list, "notify");
            assert_eq!(notify["customized"], true, "{notify}");
            assert_eq!(notify["subject"], "站点通知主题", "{notify}");
            assert_eq!(
                notify["updated_at"].as_i64(),
                Some(first[0].3),
                "list must report the stored truncated timestamp: {notify}"
            );
            assert_eq!(
                saves(&pool).await,
                [("mail_template".to_owned(), "notify".to_owned())],
                "save must be audited once"
            );

            // 2. Laravel `TrimStrings` trims `name` as well, so `" verify "` upserts `verify`
            // instead of answering 404.
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":" verify ","subject":"验证码主题","content":"<p>验证码 {{code}}</p>"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "TrimStrings name parity: {out}");
            assert_eq!(out["data"], true, "{out}");
            let names: Vec<String> = rows(&pool).await.into_iter().map(|r| r.0).collect();
            assert_eq!(
                names,
                ["notify".to_owned(), "verify".to_owned()],
                "the trimmed name must create `verify`, never a padded row"
            );
            assert_eq!(
                saves(&pool).await.last().cloned(),
                Some(("mail_template".to_owned(), "verify".to_owned())),
                "audit must record the trimmed name"
            );

            // 3. `{{var|default}}` is valid placeholder syntax for this renderer (and upstream),
            // so it satisfies the required-variable check and is stored verbatim.
            let with_default = "<p>验证码 {{code|123456}} 已发送</p>";
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"verify","subject":"默认值占位符","content":with_default})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "a placeholder with a default value is not a missing variable: {out}"
            );
            let verify = rows(&pool)
                .await
                .into_iter()
                .find(|r| r.0 == "verify")
                .expect("verify row");
            assert_eq!(verify.1, "默认值占位符");
            assert_eq!(verify.2, with_default, "content must be stored verbatim");

            // 4. A missing required placeholder is 422 and writes nothing.
            let before = rows(&pool).await;
            let audit_before = saves(&pool).await.len();
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"verify","subject":"缺少占位符","content":"<p>没有占位符</p>"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "missing `{{{{code}}}}`: {out}"
            );
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"notify","subject":"缺少通知占位符","content":"<p>{{content</p>"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "unterminated `content` placeholder: {out}"
            );
            assert_eq!(rows(&pool).await, before, "422 must not write");
            assert_eq!(saves(&pool).await.len(), audit_before, "422 must not audit");

            // 5. Blank subject/content are 422 and write nothing.
            for (subject, content) in [
                ("   ", "<p>{{content}}</p>"),
                ("主题", "   "),
                ("主题", ""),
            ] {
                let (status, out) = http_request(
                    port,
                    &api("mail/template/save"),
                    &owner,
                    Some(json!({"name":"notify","subject":subject,"content":content})),
                )
                .await;
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "blank {subject:?}/{content:?}: {out}"
                );
            }
            assert_eq!(rows(&pool).await, before, "blank input must not write");

            // 6. Subject length boundary mirrors the DB CHECK (1..=255 characters).
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"notify","subject":"主".repeat(255),"content":"<p>{{content}}</p>"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "255-character subject: {out}");
            let padded = rows(&pool)
                .await
                .into_iter()
                .find(|r| r.0 == "notify")
                .expect("notify row");
            assert_eq!(padded.1.chars().count(), 255);
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"notify","subject":"主".repeat(256),"content":"<p>{{content}}</p>"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "256-character subject: {out}"
            );
            assert_eq!(
                rows(&pool)
                    .await
                    .into_iter()
                    .find(|r| r.0 == "notify")
                    .expect("notify row")
                    .1
                    .chars()
                    .count(),
                255,
                "a rejected subject must not overwrite"
            );

            // 7. A large content is stored verbatim; an oversized one is refused without writing.
            let base = "<p>{{content}}</p>";
            let mut large = String::from(base);
            large.push_str(&"a".repeat(60000 - base.len()));
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"notify","subject":"长内容","content":large})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "60 KB content: {out}");
            assert_eq!(
                rows(&pool)
                    .await
                    .into_iter()
                    .find(|r| r.0 == "notify")
                    .expect("notify row")
                    .2,
                large
            );
            let mut too_large = large.clone();
            too_large.push_str(&"a".repeat(65537 - large.len()));
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"notify","subject":"超长内容","content":too_large})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "65537-byte content: {out}"
            );
            assert_eq!(
                rows(&pool)
                    .await
                    .into_iter()
                    .find(|r| r.0 == "notify")
                    .expect("notify row")
                    .1,
                "长内容",
                "a rejected content must not overwrite"
            );

            // 8. Real form-urlencoded save (the admin page never posts JSON).
            let (status, out) = http_form_request(
                port,
                &api("mail/template/save"),
                &owner,
                "name=mailLogin&subject=%E9%82%AE%E4%BB%B6%E7%99%BB%E5%BD%95&content=%3Cp%3E%7B%7Blink%7D%7D%3C%2Fp%3E".to_owned(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "form save: {out}");
            let login = rows(&pool)
                .await
                .into_iter()
                .find(|r| r.0 == "mailLogin")
                .expect("mailLogin row");
            assert_eq!(login.1, "邮件登录");
            assert_eq!(login.2, "<p>{{link}}</p>");

            // 9. The template name is resolved before field validation, so an unknown or absent
            // `name` is 404 (never 422) and writes nothing.
            let before = rows(&pool).await;
            let audit_before = saves(&pool).await.len();
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"noSuchTemplate","subject":"主题","content":"<p>{{content}}</p>"})),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "unknown name: {out}");
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"noSuchTemplate"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "unknown name wins over field validation: {out}"
            );
            let (status, out) =
                http_request(port, &api("mail/template/save"), &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "missing name (json): {out}");
            let (status, out) =
                http_form_request(port, &api("mail/template/save"), &owner, String::new()).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "missing name (empty form): {out}"
            );
            assert_eq!(rows(&pool).await, before, "404 must not write");
            assert_eq!(saves(&pool).await.len(), audit_before, "404 must not audit");

            // 10. `settings.manage` is required; `plans.manage` is refused and writes nothing.
            let (status, denied) = http_request(
                port,
                &api("mail/template/save"),
                &viewer,
                Some(json!({"name":"notify","subject":"越权主题","content":"<p>{{content}}</p>"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "permission boundary: {denied}"
            );
            assert_eq!(denied["data"], Value::Null);
            assert_eq!(rows(&pool).await, before, "a denied save must not write");
            assert_eq!(
                saves(&pool).await.len(),
                audit_before,
                "a denied save must not audit"
            );

            // 11. Nothing queued or sent, and the fixture still has no SMTP settings.
            let queued: i64 = db_query("SELECT count(*)::bigint AS n FROM mail_outbox")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("n");
            assert_eq!(queued, 0, "saving a template must not queue mail");
            let smtp: i64 = db_query(
                "SELECT count(*)::bigint AS n FROM tenant_settings \
                 WHERE tenant_id=sevenboard_tenant_or_null() AND key LIKE 'mail.%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("n");
            assert_eq!(smtp, 0, "fixture must stay without SMTP settings");

            // 12. Tenant isolation: A's save never touches B's row and vice versa.
            db_query(
                "INSERT INTO mail_templates(tenant_id,name,subject,content) \
                 VALUES(sevenboard_tenant_or_null(),'notify','B 通知','<p>{{content}}</p>')",
            )
            .execute(&other)
            .await
            .unwrap();
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"notify","subject":"A 覆盖","content":"<p>{{content}}</p>"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "tenant A save: {out}");
            assert_eq!(
                rows(&pool)
                    .await
                    .into_iter()
                    .find(|r| r.0 == "notify")
                    .expect("tenant A notify")
                    .1,
                "A 覆盖"
            );
            assert_eq!(
                rows(&other)
                    .await
                    .into_iter()
                    .find(|r| r.0 == "notify")
                    .expect("tenant B notify")
                    .1,
                "B 通知",
                "tenant A must not overwrite tenant B"
            );
            let a_saves = saves(&pool).await.len();

            drop(server);
            let (b_port, b_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let b_owner = session(
                &other,
                seed_admin(&other).await,
                "mail-save-other",
                json!(["settings.manage"]),
            )
            .await;
            let (status, b_out) = http_request(
                b_port,
                &api("mail/template/save"),
                &b_owner,
                Some(json!({"name":"notify","subject":"B 覆盖","content":"<p>{{content}}</p>"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "cross-tenant save: {b_out}");
            assert_eq!(
                rows(&other)
                    .await
                    .into_iter()
                    .find(|r| r.0 == "notify")
                    .expect("tenant B notify")
                    .1,
                "B 覆盖"
            );
            assert_eq!(
                rows(&pool)
                    .await
                    .into_iter()
                    .find(|r| r.0 == "notify")
                    .expect("tenant A notify")
                    .1,
                "A 覆盖",
                "tenant B must not overwrite tenant A"
            );
            assert_eq!(
                saves(&other).await,
                [("mail_template".to_owned(), "notify".to_owned())],
                "tenant B audits only its own save"
            );
            assert_eq!(saves(&pool).await.len(), a_saves, "tenant B save must not audit in A");
            drop(b_server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get(0);
            assert_eq!(schemas, 0);
            cleanup.close().await;
        })
        .await;
}

/// Upstream `V2/Admin/MailTemplateController::test` over real loopback HTTP: the send contract,
/// `settings.manage`, tenant isolation, and the configuration preconditions that must never look
/// like a delivery attempt. The only outbound contact is the in-process SMTP sink on 127.0.0.1.
#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_admin_mail_template_test_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, tenant_b) = domain_env().await;
            let owner = session(
                &pool,
                seed_admin(&pool).await,
                "mail-test-owner",
                json!(["settings.manage"]),
            )
            .await;
            let viewer = session(
                &pool,
                second_admin(&pool, "mail-test-viewer@example.invalid").await,
                "mail-test-viewer",
                json!(["plans.manage"]),
            )
            .await;
            let (sink_port, sink) = smtp_sink().await;
            let sent = || sink.lock().unwrap().clone();
            // `mail_template.test` audit rows, ordered, by template name.
            let audited = |pool: &PgPool| {
                let pool = pool.clone();
                async move {
                    db_query(
                        "SELECT resource_id FROM audit_events \
                         WHERE action='mail_template.test' ORDER BY created_at",
                    )
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| r.get::<String, _>(0))
                    .collect::<Vec<String>>()
                }
            };

            let (port, server) = start_server(&schema).await;
            let api = |p: &str| format!("/api/v2/plugintest/{p}");

            // Tenant A customises `verify` through the real admin route; tenant B owns a `verify`
            // row with a different body under the same name (seeded directly in its own schema).
            let (status, out) = http_request(
                port,
                &api("mail/template/save"),
                &owner,
                Some(json!({"name":"verify","subject":"A 验证码","content":"<p>租户A验证码 {{code}}</p>"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "seed tenant A verify: {out}");
            db_query(
                "INSERT INTO mail_templates(tenant_id,name,subject,content) \
                 VALUES(sevenboard_tenant_or_null(),'verify','B 验证码','<p>租户B验证码 {{code}}</p>')",
            )
            .execute(&other)
            .await
            .unwrap();

            // 1. Without SMTP settings nothing is sent, nothing is queued, and the caller gets a
            //    422 precondition instead of a delivery-looking 500 + failed outbox row.
            let (status, refused) = http_request(
                port,
                &api("mail/template/test"),
                &owner,
                Some(json!({"name":"verify","email":"probe@example.invalid"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "unconfigured SMTP must be a 422 precondition: {refused}"
            );
            assert!(
                refused.to_string().contains("smtp_not_configured"),
                "{refused}"
            );
            assert!(
                outbox(&pool).await.is_empty(),
                "a refused send must not queue a mail_outbox row"
            );
            assert!(sent().is_empty(), "no SMTP session expected");
            assert!(
                audited(&pool).await.is_empty(),
                "a refused send must not audit"
            );

            // 2. Configure the tenant SMTP transport against the loopback sink.
            let cfg = json!({"email_host":"127.0.0.1","email_port":sink_port,"email_username":"user",
                "email_password": mail_fixture_secret_ref(),
                "email_from_address":"noreply@example.invalid",
                "app_name":"七板","app_url":"https://panel.example.invalid"});
            let (status, saved) = http_request(port, &api("config/save"), &owner, Some(cfg)).await;
            assert_eq!(status, StatusCode::OK, "smtp fixture: {saved}");

            // 3. `TrimStrings` trims `name` and `email`; the send renders the tenant's own
            //    customised template and records exactly one `sent` row tagged with it.
            let (status, ok) = http_request(
                port,
                &api("mail/template/test"),
                &owner,
                Some(json!({"name":" verify ","email":" probe@example.invalid "})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::OK,
                "TrimStrings name/email parity: {ok}"
            );
            assert_eq!(ok["data"], true, "{ok}");
            let raw = ok.to_string();
            for leaked in ["pass", "file:", "mail.host", "email_host", "email_password"] {
                assert!(
                    !raw.contains(leaked),
                    "the response must not echo SMTP settings ({leaked}): {raw}"
                );
            }
            let rows = outbox(&pool).await;
            assert_eq!(rows.len(), 1, "exactly one delivery row: {rows:?}");
            assert_eq!(
                rows[0],
                (
                    "probe@example.invalid".to_owned(),
                    "db:verify".to_owned(),
                    "sent".to_owned()
                ),
                "the row must point at the customised template and be `sent`"
            );
            let mails = sent();
            assert_eq!(mails.len(), 1, "exactly one SMTP session: {mails:?}");
            assert!(
                mails[0].contains("租户A验证码"),
                "the tenant's own template must be rendered: {}",
                mails[0]
            );
            assert!(
                !mails[0].contains("租户B验证码"),
                "another tenant's template must never be rendered"
            );
            assert!(
                mails[0].contains("To: <probe@example.invalid>"),
                "{}",
                mails[0]
            );
            assert_eq!(
                audited(&pool).await,
                ["verify".to_owned()],
                "the send must be audited once under the template name"
            );

            // 4. Unknown and missing `name` are 404 and never queue, send or audit.
            let queued = outbox(&pool).await;
            let audit_before = audited(&pool).await;
            let (status, out) = http_request(
                port,
                &api("mail/template/test"),
                &owner,
                Some(json!({"name":"noSuchTemplate","email":"probe@example.invalid"})),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "unknown template: {out}");
            let (status, out) =
                http_request(port, &api("mail/template/test"), &owner, Some(json!({}))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "missing name (json): {out}");
            let (status, out) =
                http_form_request(port, &api("mail/template/test"), &owner, String::new()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "missing name (form): {out}");
            assert_eq!(outbox(&pool).await, queued, "404 must not queue mail");
            assert_eq!(audited(&pool).await, audit_before, "404 must not audit");
            assert_eq!(sent().len(), 1, "404 must not contact SMTP");

            // 5. `settings.manage` is required; `plans.manage` is refused and sends nothing.
            let (status, denied) = http_request(
                port,
                &api("mail/template/test"),
                &viewer,
                Some(json!({"name":"verify","email":"probe@example.invalid"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "permission boundary: {denied}"
            );
            assert_eq!(denied["data"], Value::Null);
            assert_eq!(outbox(&pool).await, queued, "a denied send must not queue");
            assert_eq!(audited(&pool).await, audit_before, "a denied send must not audit");
            assert_eq!(sent().len(), 1, "a denied send must not contact SMTP");

            // 6. A plaintext (unencrypted) non-loopback SMTP host is refused before any connection
            //    attempt: 422, no outbox row, no socket.
            let plaintext = json!({"email_host":"smtp.example.invalid","email_port":25});
            let (status, saved) =
                http_request(port, &api("config/save"), &owner, Some(plaintext)).await;
            assert_eq!(status, StatusCode::OK, "plaintext fixture: {saved}");
            let (status, refused) = http_request(
                port,
                &api("mail/template/test"),
                &owner,
                Some(json!({"name":"verify","email":"probe@example.invalid"})),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "plaintext remote SMTP must be refused: {refused}"
            );
            assert!(
                refused.to_string().contains("smtp_plaintext_refused"),
                "{refused}"
            );
            assert_eq!(
                outbox(&pool).await,
                queued,
                "a refused transport must not queue mail"
            );
            assert_eq!(sent().len(), 1, "the refused transport must not be dialled");
            assert_eq!(audited(&pool).await, audit_before);

            // 7. Tenant isolation: tenant B sends with its own credentials and template, tenant A's
            //    outbox and audit stay untouched, and B's outbox never receives A's delivery.
            drop(server);
            let (b_port, b_server) = start_server_for_tenant(&schema, &tenant_b.to_string()).await;
            let b_owner = session(
                &other,
                seed_admin(&other).await,
                "mail-test-other",
                json!(["settings.manage"]),
            )
            .await;
            assert!(
                outbox(&other).await.is_empty(),
                "tenant B must not have received tenant A's delivery"
            );
            let b_cfg = json!({"email_host":"127.0.0.1","email_port":sink_port,"email_username":"user",
                "email_password": mail_fixture_secret_ref(),
                "email_from_address":"noreply@example.invalid",
                "app_name":"七板","app_url":"https://panel.example.invalid"});
            let (status, saved) =
                http_request(b_port, &api("config/save"), &b_owner, Some(b_cfg)).await;
            assert_eq!(status, StatusCode::OK, "tenant B smtp fixture: {saved}");
            let (status, b_out) = http_request(
                b_port,
                &api("mail/template/test"),
                &b_owner,
                Some(json!({"name":"verify","email":"other@example.invalid"})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "tenant B send: {b_out}");
            let b_rows = outbox(&other).await;
            assert_eq!(
                b_rows,
                [(
                    "other@example.invalid".to_owned(),
                    "db:verify".to_owned(),
                    "sent".to_owned()
                )],
                "tenant B records only its own delivery"
            );
            let mails = sent();
            assert_eq!(mails.len(), 2, "two SMTP sessions total: {mails:?}");
            assert!(
                mails[1].contains("租户B验证码"),
                "tenant B must render its own template: {}",
                mails[1]
            );
            assert!(!mails[1].contains("租户A验证码"));
            assert!(mails[1].contains("To: <other@example.invalid>"));
            assert_eq!(outbox(&pool).await, queued, "tenant B must not write to tenant A");
            assert_eq!(
                audited(&pool).await,
                audit_before,
                "tenant B must not audit in tenant A"
            );
            assert_eq!(audited(&other).await, ["verify".to_owned()]);
            drop(b_server);

            drop_env(admin_pool, schema, vec![pool, other]).await;
            let cleanup = PgPool::connect(&env::var("SEVENBOARD_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
            let schemas: i64 = db_query(
                "SELECT count(*)::bigint FROM pg_namespace WHERE nspname LIKE 'sevenboard_test_%'",
            )
            .fetch_one(&cleanup)
            .await
            .unwrap()
            .get(0);
            assert_eq!(schemas, 0, "temporary schemas must be dropped");
            cleanup.close().await;
        })
        .await;
}

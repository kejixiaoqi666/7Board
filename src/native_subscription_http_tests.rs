//! Loopback contract for upstream `routes/web.php` route 226:
//! `GET /{subscribe_path}/{token}` -> `ClientController::subscribe`.
use super::admin_plugin_tests::{http_raw_get, start_server};
use super::commerce_tests::{domain_env, drop_env, seed_user};
use super::*;
use sha2::{Digest, Sha256};

#[tokio::test(flavor = "current_thread")]
#[ignore = "explicit disposable PostgreSQL required"]
async fn postgres_subscription_legacy_path_real_loopback_http_contract() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (admin_pool, schema, pool, other, _) = domain_env().await;
            let user = seed_user(&pool, 0).await;
            db_query("UPDATE users SET status=1, expires_at=now()+interval '30 days', traffic_limit_bytes=1073741824 WHERE id=$1")
                .bind(user)
                .execute(&pool)
                .await
                .unwrap();
            let token = derive_subscription_token(b"route-226-test-key", user, 0);
            db_query("INSERT INTO subscription_tokens(id,user_id,token_hash,generation) VALUES($1,$2,$3,0)")
                .bind(Uuid::new_v4())
                .bind(user)
                .bind(Sha256::digest(token.as_bytes()).to_vec())
                .execute(&pool)
                .await
                .unwrap();
            let (port, server) = start_server(&schema).await;

            let (status, head, body) =
                http_raw_get(port, &format!("/s/{token}?target=raw"), &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{head} {body}");
            assert!(head.to_ascii_lowercase().contains("content-type: text/plain"), "{head}");
            assert!(head.to_ascii_lowercase().contains("etag:"), "{head}");

            let (status, _, _) =
                http_raw_get(port, &format!("/wrong/{token}"), &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            let (status, _, _) =
                http_raw_get(port, "/s/not-a-valid-token", &HeaderMap::new()).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);

            drop(server);
            drop_env(admin_pool, schema, vec![pool, other]).await;
        })
        .await;
}

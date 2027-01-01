use std::sync::Arc;
use std::time::Duration;

use asterune_updates::{App, Config, router, today};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

const TOKEN: &str = "a-stats-token-of-enough-length";

async fn app(dir: &std::path::Path) -> Arc<App> {
    std::fs::create_dir_all(dir.join("channels")).unwrap();
    std::fs::write(
        dir.join("channels/beta.json"),
        r#"{"schema":1,"channel":"beta","issued":"2026-12-06T00:00:00Z"}"#,
    )
    .unwrap();
    std::fs::write(dir.join("channels/beta.json.minisig"), "untrusted comment: x\nRW…\n").unwrap();
    std::fs::write(dir.join("channels/stable.json"), r#"{"schema":1,"channel":"beta"}"#).unwrap();
    std::fs::write(dir.join("channels/stable.json.minisig"), "x").unwrap();
    let app = App::new(Config {
        source: dir.display().to_string(),
        database: dir.join("updates.sqlite"),
        listen: "127.0.0.1:0".parse().unwrap(),
        stats_token: Some(TOKEN.to_owned()),
        refresh_token: None,
        refresh_every: Duration::from_secs(60),
    })
    .await
    .unwrap();
    assert_eq!(app.refresh().await, 1);
    app
}

async fn get(app: &Arc<App>, uri: &str, token: Option<&str>) -> (StatusCode, String) {
    let mut request = Request::get(uri);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = router(app.clone()).oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn serves_manifests_and_counts_flagged_checks() {
    let dir = std::env::temp_dir().join(format!("asterune-updates-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let app = app(&dir).await;

    let (status, body) = get(&app, "/channels/beta.json?version=26.2.0-beta.1&os=linux&arch=x86_64&count=dwm", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#""channel":"beta""#));
    assert_eq!(get(&app, "/channels/beta.json.minisig", None).await.0, StatusCode::OK);
    assert_eq!(get(&app, "/channels/stable.json", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(get(&app, "/channels/../updates.sqlite", None).await.0, StatusCode::NOT_FOUND);
    get(&app, "/channels/beta.json?version=26.2.0-beta.1&os=linux&arch=x86_64&count=d", None).await;
    get(&app, "/channels/beta.json?version=26.2.0-beta.1&os=linux&arch=x86_64", None).await;
    get(&app, "/channels/beta.json?version=%22hello%22&os=linux&arch=x86_64&count=d", None).await;
    get(&app, "/channels/beta.json?version=26.2.0-beta.1&os=plan9&arch=x86_64&count=d", None).await;
    get(&app, "/channels/beta.json?version=26.2.0&os=linux&arch=x86_64&count=d", None).await;

    assert_eq!(get(&app, "/v1/installs", None).await.0, StatusCode::UNAUTHORIZED);
    let (status, body) = get(&app, "/v1/installs", Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stats: serde_json::Value = serde_json::from_str(&body).unwrap();
    let rows = stats["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{body}");
    assert_eq!(rows[0]["day"], today());
    assert_eq!((rows[0]["daily"].as_i64(), rows[0]["weekly"].as_i64(), rows[0]["monthly"].as_i64()), (Some(2), Some(1), Some(1)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn days_round_trip() {
    for day in [-1, 0, 20_428, 20_793, 30_000] {
        assert_eq!(asterune_updates::day_number(&asterune_updates::day_string(day)), Some(day));
    }
    assert_eq!(asterune_updates::day_string(20_428), "2025-12-06");
}

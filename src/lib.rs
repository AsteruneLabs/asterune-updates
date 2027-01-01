use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::json;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};

pub const CHANNELS: [&str; 3] = ["stable", "beta", "nightly"];
pub const DEFAULT_SOURCE: &str = "https://raw.githubusercontent.com/AsteruneLabs/asterune-updates/main";
const OSES: [&str; 3] = ["windows", "macos", "linux"];
const ARCHES: [&str; 2] = ["x86_64", "aarch64"];
const MANIFEST_LIMIT: usize = 4 << 20;
/// Caps distinct (channel, version, os, arch) keys per UTC day to bound table growth;
/// overflow is bucketed under version `"other"`.
const KINDS_PER_DAY: usize = 2000;

#[derive(Clone, Debug)]
pub struct Config {
    pub source: String,
    pub database: PathBuf,
    pub listen: SocketAddr,
    pub stats_token: Option<String>,
    pub refresh_token: Option<String>,
    pub refresh_every: Duration,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
        let token = |name: &str| -> Result<Option<String>> {
            let value = var(name);
            if value.as_ref().is_some_and(|value| value.len() < 24) {
                bail!("{name} must be at least 24 characters");
            }
            Ok(value)
        };
        Ok(Self {
            source: var("UPDATES_SOURCE").unwrap_or_else(|| DEFAULT_SOURCE.to_owned()),
            database: var("UPDATES_DATABASE").unwrap_or_else(|| "updates.sqlite".to_owned()).into(),
            listen: var("UPDATES_LISTEN").as_deref().unwrap_or("0.0.0.0:8080").parse()?,
            stats_token: token("UPDATES_STATS_TOKEN")?,
            refresh_token: token("UPDATES_REFRESH_TOKEN")?,
            refresh_every: Duration::from_secs(
                var("UPDATES_REFRESH_SECONDS").map(|value| value.parse()).transpose()?.unwrap_or(60),
            ),
        })
    }
}

#[derive(Clone)]
struct Channel {
    manifest: Bytes,
    signature: Bytes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub daily: u64,
    pub weekly: u64,
    pub monthly: u64,
}

/// (day, channel, version, os, arch)
type Key = (String, String, String, String, String);

pub struct App {
    pub config: Config,
    channels: RwLock<HashMap<String, Channel>>,
    pending: Mutex<BTreeMap<Key, Tally>>,
    kinds: Mutex<(String, HashSet<(String, String, String, String)>)>,
    pub db: SqlitePool,
    http: reqwest::Client,
}

impl App {
    pub async fn new(config: Config) -> Result<Arc<Self>> {
        let options = SqliteConnectOptions::new()
            .filename(&config.database)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let db = SqlitePool::connect_with(options).await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS checks (
                day TEXT NOT NULL, channel TEXT NOT NULL, version TEXT NOT NULL,
                os TEXT NOT NULL, arch TEXT NOT NULL,
                daily INTEGER NOT NULL DEFAULT 0, weekly INTEGER NOT NULL DEFAULT 0,
                monthly INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (day, channel, version, os, arch)
            )",
        )
        .execute(&db)
        .await?;
        Ok(Arc::new(Self {
            config,
            channels: RwLock::new(HashMap::new()),
            pending: Mutex::new(BTreeMap::new()),
            kinds: Mutex::new((String::new(), HashSet::new())),
            db,
            http: reqwest::Client::builder()
                .user_agent("asterune-updates")
                .timeout(Duration::from_secs(20))
                .build()?,
        }))
    }

    pub async fn refresh(&self) -> usize {
        let mut read = 0;
        for channel in CHANNELS {
            match self.read_channel(channel).await {
                Ok(Some(files)) => {
                    self.channels.write().unwrap().insert(channel.to_owned(), files);
                    read += 1;
                }
                Ok(None) => {}
                Err(error) => tracing::warn!("cannot read the {channel} manifest: {error:#}"),
            }
        }
        read
    }

    async fn read_channel(&self, channel: &str) -> Result<Option<Channel>> {
        let manifest = match self.fetch(&format!("channels/{channel}.json")).await? {
            Some(bytes) => bytes,
            None => return Ok(None),
        };
        let signature = self
            .fetch(&format!("channels/{channel}.json.minisig"))
            .await?
            .context("the manifest has no signature beside it")?;
        #[derive(Deserialize)]
        struct Head {
            schema: u32,
            channel: String,
        }
        let head: Head = serde_json::from_slice(&manifest).context("not a manifest")?;
        if head.schema != 1 || head.channel != channel {
            bail!("it says schema {} channel {}", head.schema, head.channel);
        }
        Ok(Some(Channel { manifest, signature }))
    }

    async fn fetch(&self, relative: &str) -> Result<Option<Bytes>> {
        let source = self.config.source.trim_end_matches('/');
        if source.starts_with("https://") || source.starts_with("http://") {
            let response = self.http.get(format!("{source}/{relative}")).send().await?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let response = response.error_for_status()?;
            let bytes = response.bytes().await?;
            if bytes.len() > MANIFEST_LIMIT {
                bail!("{relative} is too large");
            }
            Ok(Some(bytes))
        } else {
            match tokio::fs::read(PathBuf::from(source).join(relative)).await {
                Ok(bytes) => Ok(Some(bytes.into())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        }
    }

    fn count(&self, day: String, channel: &str, check: &Check) {
        let Some(flag) = check.count.as_deref() else { return };
        let (weekly, monthly) = match flag {
            "d" => (0, 0),
            "dw" => (1, 0),
            "dwm" => (1, 1),
            _ => return,
        };
        let (Some(version), Some(os), Some(arch)) = (&check.version, &check.os, &check.arch) else {
            return;
        };
        if !is_version(version, channel) || !OSES.contains(&os.as_str()) || !ARCHES.contains(&arch.as_str()) {
            return;
        }
        let version = {
            let mut kinds = self.kinds.lock().unwrap();
            if kinds.0 != day {
                *kinds = (day.clone(), HashSet::new());
            }
            let kind = (channel.to_owned(), version.clone(), os.clone(), arch.clone());
            if kinds.1.contains(&kind) || kinds.1.len() < KINDS_PER_DAY {
                kinds.1.insert(kind);
                version.clone()
            } else {
                "other".to_owned()
            }
        };
        let key = (day, channel.to_owned(), version, os.clone(), arch.clone());
        let mut pending = self.pending.lock().unwrap();
        let tally = pending.entry(key).or_default();
        tally.daily += 1;
        tally.weekly += weekly;
        tally.monthly += monthly;
    }

    pub async fn flush(&self) -> Result<()> {
        let batch = std::mem::take(&mut *self.pending.lock().unwrap());
        if batch.is_empty() {
            return Ok(());
        }
        let mut transaction = self.db.begin().await?;
        for ((day, channel, version, os, arch), tally) in &batch {
            sqlx::query(
                "INSERT INTO checks (day, channel, version, os, arch, daily, weekly, monthly)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (day, channel, version, os, arch) DO UPDATE SET
                   daily = daily + excluded.daily,
                   weekly = weekly + excluded.weekly,
                   monthly = monthly + excluded.monthly",
            )
            .bind(day)
            .bind(channel)
            .bind(version)
            .bind(os)
            .bind(arch)
            .bind(tally.daily as i64)
            .bind(tally.weekly as i64)
            .bind(tally.monthly as i64)
            .execute(&mut *transaction)
            .await?;
        }
        if let Err(error) = transaction.commit().await {
            let mut pending = self.pending.lock().unwrap();
            for (key, tally) in batch {
                let into = pending.entry(key).or_default();
                into.daily += tally.daily;
                into.weekly += tally.weekly;
                into.monthly += tally.monthly;
            }
            return Err(error.into());
        }
        Ok(())
    }
}

fn is_version(text: &str, channel: &str) -> bool {
    let well_formed = (5..=40).contains(&text.len())
        && text.chars().next().is_some_and(|c| c.is_ascii_digit())
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'));
    well_formed
        && match channel {
            "stable" => !text.contains('-'),
            "beta" => text.contains("-beta."),
            "nightly" => text.contains("-nightly."),
            _ => false,
        }
}

#[derive(Debug, Default, Deserialize)]
pub struct Check {
    pub version: Option<String>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub count: Option<String>,
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/channels/{file}", get(channel_file))
        .route("/v1/refresh", post(refresh))
        .route("/v1/installs", get(installs))
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(app)
}

async fn health(State(app): State<Arc<App>>) -> Response {
    let loaded: Vec<String> = app.channels.read().unwrap().keys().cloned().collect();
    let database = sqlx::query("SELECT 1").execute(&app.db).await.is_ok();
    let status = if database { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, Json(json!({ "ok": database, "channels": loaded }))).into_response()
}

async fn channel_file(
    State(app): State<Arc<App>>,
    Path(file): Path<String>,
    Query(check): Query<Check>,
) -> Response {
    let (name, signature) = match file.strip_suffix(".json.minisig") {
        Some(name) => (name, true),
        None => match file.strip_suffix(".json") {
            Some(name) => (name, false),
            None => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    let Some(files) = app.channels.read().unwrap().get(name).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !signature {
        app.count(today(), name, &check);
    }
    let (body, kind) = if signature {
        (files.signature, "text/plain; charset=utf-8")
    } else {
        (files.manifest, "application/json")
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    // Prevent caching so update checks reach origin for counting and new manifests take effect immediately.
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    (headers, body).into_response()
}

fn bearer(headers: &HeaderMap) -> &str {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default()
}

fn same_secret(given: &str, expected: &str) -> bool {
    given.len() == expected.len()
        && given.bytes().zip(expected.bytes()).fold(0u8, |difference, (a, b)| difference | (a ^ b)) == 0
}

async fn refresh(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let Some(token) = &app.config.refresh_token else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !same_secret(bearer(&headers), token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let read = app.refresh().await;
    Json(json!({ "channels": read })).into_response()
}

#[derive(Debug, Deserialize)]
struct Range {
    from: Option<String>,
    to: Option<String>,
}

async fn installs(State(app): State<Arc<App>>, headers: HeaderMap, Query(range): Query<Range>) -> Response {
    let Some(token) = &app.config.stats_token else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !same_secret(bearer(&headers), token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let _ = app.flush().await;
    let to = range.to.unwrap_or_else(today);
    let from = range.from.unwrap_or_else(|| day_string(day_number(&to).unwrap_or(0) - 89));
    if day_number(&from).is_none() || day_number(&to).is_none() {
        return (StatusCode::BAD_REQUEST, "from and to are YYYY-MM-DD").into_response();
    }
    let rows: Result<Vec<(String, String, String, String, String, i64, i64, i64)>, _> = sqlx::query_as(
        "SELECT day, channel, version, os, arch, daily, weekly, monthly FROM checks
         WHERE day >= ? AND day <= ? ORDER BY day, channel, version, os, arch",
    )
    .bind(&from)
    .bind(&to)
    .fetch_all(&app.db)
    .await;
    match rows {
        Ok(rows) => Json(json!({
            "from": from,
            "to": to,
            "rows": rows.into_iter().map(|(day, channel, version, os, arch, daily, weekly, monthly)| json!({
                "day": day, "channel": channel, "version": version, "os": os, "arch": arch,
                "daily": daily, "weekly": weekly, "monthly": monthly,
            })).collect::<Vec<_>>(),
        }))
        .into_response(),
        Err(error) => {
            tracing::warn!("reading the rollups failed: {error}");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

pub async fn background(app: Arc<App>) {
    let mut refresh = tokio::time::interval(app.config.refresh_every);
    let mut flush = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            _ = refresh.tick() => { app.refresh().await; }
            _ = flush.tick() => {
                if let Err(error) = app.flush().await {
                    tracing::warn!("writing counts failed: {error}");
                }
            }
        }
    }
}

pub fn today() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    day_string((seconds / 86_400) as i64)
}

/// Formats days since 1970-01-01 as `YYYY-MM-DD`.
pub fn day_string(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Parses `YYYY-MM-DD` into days since 1970-01-01.
pub fn day_number(text: &str) -> Option<i64> {
    let mut parts = text.split('-');
    let (year, month, day): (i64, i64, i64) = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

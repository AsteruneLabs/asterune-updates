# asterune-updates

Update manifest server for `https://updates.asterune.com` and git history of published channel manifests.

- `channels/` stores signed channel manifests (`stable`, `beta`, `nightly`). Release workflows in the engine repository commit manifests here (see [`docs/technical/releasing.md`](https://github.com/AsteruneLabs/asterune/blob/main/docs/technical/releasing.md)).
- `src/` contains the Axum HTTP server that serves manifests from memory and aggregates anonymous daily/weekly/monthly update-check counts in SQLite.
- GitHub Pages mirrors `channels/` as a fallback at `https://asterunelabs.github.io/asterune-updates/channels/<channel>.json`.

## Verification Model

Clients (Studio, CLI, and `setup-asterune`) verify manifests locally against an embedded minisign public key. Clients reject manifests that:

- fail signature verification,
- are expired (manifests expire 14 days after signing and are re-signed weekly),
- are older than the last accepted manifest, or
- declare a different channel than requested.

Downloaded release artifacts are verified against the SHA-256 digests in the manifest. A compromised server or fallback mirror can withhold updates but cannot forge them.

## Install Counting

Clients check for updates on launch and every 2 hours. Automated checks set `count=d` on the first check of a UTC day, `count=dw` on the first check of a UTC week (Monday-Sunday), and `count=dwm` on the first check of a calendar month. Manual "Check now" requests omit `count`.

Only requests with a valid `count` flag and a version matching the requested channel are tallied into `(day, channel, version, os, arch)` rows:

| Column | Aggregation window | Metric |
| --- | --- | --- |
| `daily` | Single UTC day | Daily active installs |
| `weekly` | UTC week (Mon-Sun) | Weekly active installs |
| `monthly` | Calendar month | Monthly active installs |

Distinct `(channel, version, os, arch)` keys are capped at 2,000 per UTC day; overflow is bucketed under version `other` to prevent unbounded table growth from forged version strings.

No client IDs, IP addresses (Caddy disables access logs), or install timestamps are stored. Requests to the GitHub Pages fallback are not counted. Disabling update checks in Studio (Settings -> Updates, or `ASTERUNE_UPDATES=off`) stops all requests.

## API

| Route | Description |
| --- | --- |
| `GET /channels/<channel>.json` | Channel manifest. Optional query params: `version`, `os`, `arch`, `count`. |
| `GET /channels/<channel>.json.minisig` | Detached minisign signature for the manifest. |
| `GET /v1/installs?from=YYYY-MM-DD&to=YYYY-MM-DD` | Aggregated check counts (default: last 90 days). Requires `Authorization: Bearer $UPDATES_STATS_TOKEN`. |
| `POST /v1/refresh` | Reloads manifests from `UPDATES_SOURCE` immediately. Requires `Authorization: Bearer $UPDATES_REFRESH_TOKEN`. |
| `GET /health` | Returns `{"ok": true, "channels": [...]}`. |

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `UPDATES_SOURCE` | Raw GitHub URL for this repo | Local directory or HTTP(S) base URL containing `channels/`. |
| `UPDATES_DATABASE` | `updates.sqlite` (`/data/updates.sqlite` in container) | SQLite database path for install rollups. |
| `UPDATES_LISTEN` | `0.0.0.0:8080` | Bind address. |
| `UPDATES_STATS_TOKEN` | unset | Bearer token (min 24 chars) enabling `GET /v1/installs`. |
| `UPDATES_REFRESH_TOKEN` | unset | Bearer token (min 24 chars) enabling `POST /v1/refresh`. |
| `UPDATES_REFRESH_SECONDS` | `60` | Manifest reload interval in seconds. |

## Deployment

```sh
deploy/build.sh
cp deploy/.env.example deploy/.env   # set tokens
cd deploy && docker compose up -d
```

Point `updates.asterune.com` at the host; Caddy provisions TLS automatically.

## Development

```sh
cargo test
UPDATES_SOURCE=. cargo run    # serves ./channels on :8080
```

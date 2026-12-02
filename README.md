# raid-composition-discord-bot

Discord bot for the raid composition app. It sits in guild Discord servers, watches their members,
and reports server metadata and members (nicknames included) to the backend's internal API, so the
site can show the name people use in their guild's server.

The bot owns no data and has no database. The backend decides what to keep: it stores members only
for servers a guild has linked, and purges them 30 days after they leave or the link ends.

## How it works

- **Gateway** (intents `GUILDS` and `GUILD_MEMBERS` only; no message content, no presences):
  - Server joined, or seen on connect → report the server, then run a full sync.
  - Server renamed or icon changed → report the server.
  - Bot removed from a server → report `bot_present: false`; the backend treats every member as gone.
  - Member joins or changes → report the member. Member leaves → report the leave.
- **Full sync**: pages through `GET /guilds/{id}/members` (1000 per page) and sends each page as one
  chunk under a single `sync_id`. The last page is flagged `complete`, and the backend marks
  members that sync did not see as left. A sync that fails part-way never sends `complete`.
  At most one full sync runs per server. Every server is fully synced again every
  `FULL_SYNC_INTERVAL_SECS`, which repairs anything a missed event left behind.
- **Backend calls** carry `Authorization: Bearer $INTERNAL_API_TOKEN`. Server errors and network
  failures are retried with backoff (0.5 s doubling to 30 s, six attempts); `4xx` responses are not.

## Internal API

Port `INTERNAL_PORT` (default `8090`), cluster-internal only.

| Method | Path | Auth | Response |
| --- | --- | --- | --- |
| `GET` | `/healthz` | none | `200` while the process runs |
| `GET` | `/readyz` | none | `200` while the gateway session is connected, else `503` |
| `POST` | `/internal/v1/servers/{guild_id}/resync` | bearer | `202` sync queued (or already running), `404` bot not in that server, `401` bad token |

## Configuration

| Variable | Default | Description |
| --- | --- | --- |
| `DISCORD_BOT_TOKEN` | required | Bot token of the Discord application. Lives only in the bot's Secret. |
| `INTERNAL_API_TOKEN` | required | Shared with the backend; at least 32 bytes. |
| `BACKEND_INTERNAL_URL` | `http://raid-composition-backend:8001` | Backend internal listener. |
| `INTERNAL_PORT` | `8090` | Port of the bot's internal API. |
| `FULL_SYNC_INTERVAL_SECS` | `21600` | Seconds between periodic full syncs (minimum 300). |
| `RUST_LOG` | `info,serenity=warn,tracing::span=warn` | `env_logger` filter; serenity is noisy at `info`. |

The Discord application needs a Bot user with the **Server Members Intent** enabled. Run a single
replica: one gateway session per token.

## Running locally

Run the backend first (its internal listener is on `127.0.0.1:8001`), then:

```bash
cp .env.example .env   # fill in DISCORD_BOT_TOKEN and INTERNAL_API_TOKEN
cargo run
```

## Tests

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

`contract_every_call_is_accepted_by_the_backend` is ignored by default. It runs every backend
call against a live backend whose server `CONTRACT_GUILD_ID` is linked to a guild:

```bash
BACKEND_INTERNAL_URL=http://127.0.0.1:8001 INTERNAL_API_TOKEN=... CONTRACT_GUILD_ID=... \
  cargo test contract -- --ignored
```

## Deployment

GitLab CI (`.gitlab-ci.yml`): validate (fmt, clippy, tests) → build the image (pushed as
`:<commit SHA>` on the default branch) → promote the tag into
`homelab-infra/applications/raid-composition/k8s/discord-bot/kustomization.yaml`. Argo CD deploys it.
GitHub is a plain mirror.

# Waypoint server

The VRC Waypoint server: a Cloudflare Worker written in Rust (`workers-rs`, WASM) with D1 (SQLite)
for storage.

- Accounts are an Ed25519 device key. Login signs a short-lived server challenge. The VRChat id and
  name are claims the server can't verify.
- Hubs, members, roles, invites (`/v1`) and a public invite page (`/i/<code>`).
- `POST /v1/sync` is the one periodic call: presence in, changed hubs and roster out.
- `GET /v1/live` is a WebSocket over which open apps are told about changes at once
  ([Push](#push-to-open-apps)). Without it the next sync brings the same.
- Presence is one small D1 row per account (coarse state + timestamp). No world names, no players.
- Types and rules shared with the app live in `../shared`.
- Public legal pages in English and German: `/terms` and `/nutzungsbedingungen`, `/privacy` and
  `/datenschutz`, `/imprint` and `/impressum` (text in `assets/legal/*.html`, frame in `src/page.rs`).
  Change both languages together, and `LEGAL_DATE` with them. `GET /v1/me/export` is the data export of
  the signed-in account. Keep the privacy texts and the export in step with the tables in `migrations/`
  when data is added.

## Test

```
cargo test                                  # unit tests (challenge, signatures)
cargo clippy --target wasm32-unknown-unknown -- -D warnings

# end to end against a local Worker (two terminals)
# .dev.vars (not in git; the test runs its own fake Discord on port 9911):
#   CHALLENGE_KEY=localdevkeylocaldevkeylocaldevkey1234
#   DISCORD_CLIENT_SECRET=local
#   DISCORD_API=http://127.0.0.1:9911
#   DEVELOPER_DISCORD_IDS=400000000000000001
#   GLOBAL_HUB_OWNER=usr_11111111-2222-4333-8444-555555555555
# A second run needs a fresh database: delete .wrangler/state and apply the migrations again.
npx wrangler@4 d1 migrations apply DB --local --env local
npx wrangler@4 dev --env local --port 8787
WAYPOINT_URL=http://127.0.0.1:8787 cargo test --test e2e -- --ignored --nocapture
```

## Two servers

| | dev | production |
|---|---|---|
| Address | `waypoint-dev.rezzyowo.net` | `waypoint.rezzyowo.net` |
| Used by | dev launcher, `cargo run` | main launcher (every user) |
| Worker | `waypoint-dev` | `waypoint` |
| Database | `waypoint-dev` | `waypoint` (EU only) |
| Daily backup | no | bucket `waypoint-backups` (EU only) |
| Deploy from | `develop` | `main` |

They share no accounts, hubs or invites. Both are in `wrangler.toml`; production is
`[env.production]`. A variable, database or rate limit has to be added to each of them.

## Deploy

```
powershell -ExecutionPolicy Bypass -File .\server\deploy-dev.ps1
powershell -ExecutionPolicy Bypass -File .\server\deploy-prod.ps1
```

Both apply new migrations, deploy the Worker and create the `CHALLENGE_KEY` secret if it is missing.
`deploy-prod.ps1` only runs from a clean checkout of `main` (`-AnyBranch` allows another branch) and
first prints a restore point of the database. Try every change on dev first.

A release that needs a newer server: deploy production before the *Dev build* workflow runs on `main`.

### First time only

1. In the [Discord app](https://discord.com/developers/applications/1584242984164003893/oauth2), add
   the redirect `https://waypoint.rezzyowo.net/v1/auth/discord/callback` and save.
2. Run `deploy-prod.ps1`. It also creates the DNS record.
3. In the Cloudflare dashboard, open Workers & Pages > `waypoint` > Settings > Variables and
   Secrets and add `DISCORD_CLIENT_SECRET`, `DEVELOPER_DISCORD_IDS` and `GLOBAL_HUB_OWNER` as type *Secret*. Use the
   dashboard: pasting the Discord secret into `wrangler secret put` has failed before. Discord shows
   a secret only once; if it isn't saved anywhere, *Reset Secret* makes a new one, which then has to
   go into `waypoint-dev` too.
4. Open `https://waypoint.rezzyowo.net/v1/bootstrap` (JSON with `"api":1`), then log in with the app.

## Undo a bad deploy

Run these in `server/`. Without `--env production` they act on dev.

- **Code:** `npx.cmd wrangler@4 rollback --env production` puts the previous version back. The
  database stays as it is.
- **Data:** `npx.cmd wrangler@4 d1 time-travel restore DB --env production --bookmark=<bookmark>`,
  with the restore point the deploy printed (or `--timestamp=<time>`). Cloudflare keeps 7 days on
  the Free plan and 30 days on the paid one. Everything written since then is lost.

## Backups

Every night at 03:17 UTC the production Worker writes `waypoint-<date>.sql` into the R2 bucket
`waypoint-backups` (`src/backup.rs`); the bucket deletes files after 14 days. This is for the case
that the database itself is gone. Sessions, presence and the health history are left out: apps log
in again on their own. A file holds personal data, so delete local copies after use.

Look at the bucket now and then: a failed backup only shows in the Worker's live log.

To restore into a new database:

1. `npx.cmd wrangler@4 d1 create waypoint-restored --jurisdiction eu`, then put its name and id into
   `[[env.production.d1_databases]]` in `wrangler.toml`.
2. `npx.cmd wrangler@4 d1 migrations apply DB --remote --env production`
3. `npx.cmd wrangler@4 r2 object get waypoint-backups/waypoint-<date>.sql --remote --jurisdiction eu --file backup.sql`
4. `npx.cmd wrangler@4 d1 execute DB --remote --env production --file backup.sql`
5. Commit the change and run `deploy-prod.ps1`.

## Secrets and settings

Secrets are never in git, and each Worker has its own.

| Name | Kind | Meaning |
|---|---|---|
| `CHALLENGE_KEY` | secret | 32+ random characters, signs login challenges |
| `DISCORD_CLIENT_ID` | var | Discord application id (in `wrangler.toml`); login with Discord is mandatory |
| `DISCORD_CLIENT_SECRET` | secret | Discord OAuth secret, set in the Cloudflare dashboard. Register the redirect `<PUBLIC_URL>/v1/auth/discord/callback` in the Discord app |
| `PUBLIC_URL` | var | public address of the Worker, used for the Discord redirect |
| `DEVELOPER_DISCORD_IDS` | secret | comma separated Discord user ids allowed to create global hubs (Discord: Settings > Advanced > Developer Mode, then right click yourself > Copy User ID) |
| `GLOBAL_HUB_OWNER` | secret | VRChat user id (`usr_…`) of the account that owns every global hub's instances. Without it, global hubs can't be created or moved, and existing ones keep the owner they were made with |
| `POLL_SECS`, `POLL_SECS_IDLE` | var | sync interval for the app, changeable to save cost |
| `LIVE_CACHE_SECS` | var | how long the counts of the global hubs are reused, 15 if missing; keeps database reads low |
| `LIVE_JURISDICTION` | var | where the push object may run (`eu`); empty: anywhere |
| `DOWNLOAD_URL` | var | https link where people get the app, shown on invite pages; empty: no link |
| `MAINTENANCE` | var | `true` makes everything except bootstrap and login answer 503 |
| `MIN_APP_VERSION` | var | shown to apps through `/v1/bootstrap`; older apps stay locked until they update, so publish that version first |

A member who is removed from a hub can't return with an invite made before that (`hub_bans`,
migration 0006); a newer invite works. Within one hub a VRChat id can be claimed only once.

## Global hubs

Developers create, edit and delete them in the app (up to 5). Everyone sees them on Home.

- A global hub is one place with as many instances as it needs, up to 50: `Home`, `Home-2`,
  `Home-3`, and so on. Each holds `per_instance` people (1 to 80).
- They all run through one VRChat account, `GLOBAL_HUB_OWNER`, which VRChat shows as the host. The
  server puts it into every global hub's link, whatever the app sent, and makes the instance
  Friends+ (public and group instances have no personal owner and stay as they are). The account
  doesn't have to be online; only it can remove people. When it changes, apps follow with their next
  sync; people who are in the old instance stay there until they next go to the hub.
- `POST /v1/hubs/<id>/place` keeps a place for the caller in the lowest instance with room, or in
  the one they are already in. The table `seats` has one row per person and hub; a row counts for
  5 minutes without news.
- The server can't see VRChat. The app asks VRChat about the instance with the player's own login
  and, if it is full or closed, asks for the next one. "Full" moves only the player who saw it.
  "Closed" (table `closed_instances`) counts for everyone after 3 accounts said so, for a day.
- Every sync answer carries `places`: how many people are in the hub, over how many instances, and
  which instance the caller would go to now.
- Changing the place (world, name, region or access) starts again at the first instance. Apps
  follow with their next sync.

Deploy the server before an app that uses this. Needs migration `0007_global_instances.sql`.

## Push to open apps

One Durable Object (`src/live.rs`, binding `LIVE`) holds a WebSocket per open app. It stores nothing but
its own alarm; the truth stays in D1. Kinds of messages (`LiveMsg` in `../shared/src/wire.rs`):

- `presence`: a member of a hub came, went or changed state. Only that hub's members get it.
- `counts`: people in the global hubs, to everyone. Changes within a second or more (up to 15 with many
  apps) share one count, because counting reads a row per person online.
- `sync`: a hub, its members or an announcement changed; the app syncs at once.

The app reads VRChat's log to notice that the player entered or left an instance, and reports that with
an extra sync. The regular sync stays and corrects whatever a lost message left wrong. The server can't
notice that an app was closed: that person fades out after `POLL_SECS_IDLE` + 60 seconds.

`Live` was added with a Durable Object migration (`[[migrations]]` in `wrangler.toml`). Cloudflare can't
roll back to a version from before it: to undo it, deploy the older code with that entry still in place.

## Status and uptime

A cron trigger (`*/5 * * * *`) times a database round trip and writes one row per 5 minute slot
into `health` (migration 0003), and the day's total into `health_days` (0008). `GET /v1/status` (public,
no user data, reused for a minute) turns that into the
state, the newest check, a 30 day uptime percentage and one value per day. A slot with no row
counts as down, so a Worker or D1 outage lowers the number. Rows older than 31 days are deleted.

## Cost

The Free plan stops at 100,000 requests, 100,000 written rows and 5 million read rows a day, shared by
dev and production. Past that the server answers with errors until midnight UTC. An open app makes about
120 requests an hour (one sync and one status a minute), so 100,000 are used up by about 200 people who
keep it open 4 hours a day, or 35 who never close it. Use the $5/month plan for a public release, and set
Cloudflare billing alerts: there is no hard spending cap.

The push object has its own allowance (100,000 requests a day on the Free plan). It uses one request per
connection, per change and per count; messages to the apps are free, and it sleeps in between.

## Remove a hub or an account

There is no button for this yet. Open the Cloudflare dashboard, Storage & Databases > D1 > `waypoint` >
Console, and run one line at a time. Look first, then change:

```sql
SELECT h.id, h.name, h.owner_id, a.display_name, a.usr_id FROM hubs h LEFT JOIN accounts a ON a.id = h.owner_id WHERE h.name LIKE '%part of the name%';
UPDATE hubs SET name = 'Renamed hub', rev = rev + 1 WHERE id = '<hub id>';
DELETE FROM hubs WHERE id = '<hub id>';
```

Members, invites and places go with the hub. To remove an account, delete the hubs it owns first:

```sql
DELETE FROM hubs WHERE owner_id = '<account id>' AND kind = 'hub';
DELETE FROM accounts WHERE id = '<account id>';
```

This does not stop the person from signing up again.

## Admin stats and announcements (developers)

Developers (Discord ids in `DEVELOPER_DISCORD_IDS`) see an **Admin** tab in Settings.

- `GET /v1/admin/stats`: online now (synced in the last 5 minutes), in game, users in the last
  24 hours and 30 days, accounts, hubs, plus the announcements that are still running. Counts only.
  "Last seen" is written at most every 10 minutes per account.
- `POST /v1/admin/announcements` and `DELETE /v1/admin/announcements/<id>`: publish or remove a
  message (info, warning or critical; critical cannot be closed). Running announcements ride along
  with every `/v1/sync` answer and show on the app's Home page.

Needs migration `0004_admin.sql` (the deploy script applies it).

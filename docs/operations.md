# Operations

This page covers running TatuTime in production: upgrades, backup and restore,
file ownership, container hardening, health and logs, and the background
scheduler. Configuration details live in [Configuration](configuration.md).

## Persistence and upgrades

Everything an installation knows lives in the data directory
(`TATU_DATA_DIR`, `/data` in the image). The container itself is disposable;
the volume is the installation. Users, entries, invoices, expenses, settings,
the credential vault, session key and scheduler state all survive a container
recreation.

```sh
docker compose build --pull
docker compose up -d
```

Compose builds the local `tatutime:latest` image from this repository
(`build: .`), so `docker compose pull` does **not** fetch the published GHCR
image. To run the published image instead, pull it and tag it locally under the
name Compose expects:

```sh
docker pull 192.168.2.252:3000/tatuhq/tatutime:latest
docker tag 192.168.2.252:3000/tatuhq/tatutime:latest tatutime:latest
docker compose up -d
```

Nothing needs to be reconfigured after an image update. A pinned published
image works the same way: pull its `<version>` (or `sha-<short>`) tag, tag it
`tatutime:latest` locally and recreate the container. The data layout is
summarised in [Storage and retention](storage-and-retention.md).

## Backup and restore

### Scheduled and manual ZIP backups (Settings → Backup)

Every authenticated admin can open **Settings → Backup** to enable scheduled
backups, choose a cadence (`daily`, `weekly` on Monday or `monthly` on the 1st)
and set the time. Settings shows the server's local time zone, which is what the
time is interpreted in. **Back up now** writes an archive immediately.

A backup is a plain, **unencrypted ZIP** of everything below the data directory
(`TATU_DATA_DIR`). Files sit at the archive root — there is no `Data/` prefix
— so restoring means stopping the server and extracting the ZIP into the data
directory. Since v0.2.76 the first ZIP entry is a `manifest.json` recording the
crate version and a sha256 for every archived file (#614); the store never
reads it back as a document, so extracting the whole ZIP (manifest included)
is still a valid restore. Check an archive without extracting it with
`tatu-time --verify FILE` (see [Operator CLI](#operator-cli)). Archives are
written to a `Backup` folder next to the data directory
(`/Backup` in the image) and named
`<datetime>_tatutime-backup_<company>.zip`, using the company name from
Settings → Company. `TATU_BACKUP_DIR` overrides the location. A later backup
leaves a restored root `manifest.json` out of the archive — the name is
reserved for the manifest entry itself (#614).

Because the archive contains `secrets.bin` and (unless you use an external key)
`vault.key`, treat it exactly like the data directory: protect it, and keep a
separate copy of the key if the archive is stored off-site. Scheduled backups
are never deleted automatically.

### Operator CLI

The image ships an operator CLI on the same binary:

```sh
tatu-time --backup FILE    # archive the data dir to FILE (tar.gz + manifest)
tatu-time --restore FILE   # unpack a backup into the data dir (--force to overwrite)
tatu-time --verify FILE    # check a backup archive (ZIP or tar.gz) against its manifest
tatu-time --health         # probe the local server's /healthz
tatu-time --version        # print the version
```

A backup is a plain `tar.gz` with a `manifest.json` recording the crate version
and a sha256 for every file. A restore verifies the checksums before writing. It
refuses a non-empty data directory unless `--force` is given, and it warns when
the archive carries a vault store while no key is configured.

`--verify` checks an archive against that manifest **without** extracting it:
it streams every entry, recomputes the sha256 digests (never trusting the
declared ones), and fails on a mismatch, a missing or extra file, or a
truncated archive. It accepts both the CLI `tar.gz` archives and the in-app
Settings → Backup ZIPs, whose first entry is a `manifest.json` (#614). It
exits non-zero with a message on failure, so it works in a health check.
Archives written before v0.2.76 carry no manifest — verification fails on them
with a clear message; they remain extractable by hand, they just cannot be
proven.
A restore is all-or-nothing (#613): every file is verified into a staging folder
beside the data directory first, then the old tree is renamed aside, the staging
folder is renamed into its place, and the old tree is removed. A crash or error
at any point leaves the previous data directory intact — the server never boots
on a half-published mix. A crash between the two renames parks the old tree in
a `.restoring.old` folder beside the data directory; the next restore puts it
back before anything else, so a failed retry never destroys the pre-restore
data. With `--force` the restored data directory is exactly
the archive: files that are not in it do not survive. The restore refuses to run
while the server is up — it takes the same `<data>/.server.lock` the server
holds for its whole lifetime, so stop the server (or scale it down) first.

### With the Compose `cli` profile

The `tatutime-cli` service runs the same image against the same
`tatutime-data` volume. It is in the optional `cli` profile.

```sh
# back up
docker compose --profile cli run --rm tatutime-cli \
  --backup /backups/monday.tar.gz

# restore (stop the server first — the CLI refuses while .server.lock is held)
docker compose stop tatutime
docker compose --profile cli run --rm tatutime-cli \
  --restore /backups/monday.tar.gz
docker compose up -d tatutime
```

`/backups` maps to `TATU_BACKUP_DIR` (default `./backups`) and must be
writable by uid 10001. Back up while the server is stopped, or accept a torn
snapshot across collections.

The server service mounts `${TATU_BACKUP_DIR:-tatutime-backups}` at
`/Backup`, where Settings → Backup writes its ZIPs. Setting
`TATU_BACKUP_DIR=./backups` makes both the in-app ZIPs and the CLI archives
share one host folder (mounted at `/Backup` and `/backups` respectively).

**Keep the vault key with the backup.** Unless you use an external
`TATU_SECRET_KEY[_FILE]`, the generated `<data>/vault.key` is inside the data
directory, so the backup contains both `secrets.bin` and the key that decrypts
it. Protect the archive accordingly, keep a separate copy of `vault.key`, or
supply the key externally and store that copy with the backup. Without the key
the stored credentials are permanently unreadable.

## Bind mounts and file ownership

The image runs as numeric uid/gid `10001:10001` and never changes identity. A
bind-mounted host directory must be writable by that uid:

```sh
mkdir -p ./Data
sudo chown -R 10001:10001 ./Data
```

A named volume is the recommended default and needs no ownership step. On
Unraid, run `chown -R 10001:10001 /mnt/user/appdata/tatutime` before the first
start; see the [Unraid runbook](../deploy/unraid/README.md).

## Container hardening

The server needs no writable path outside `/data`, so the image and both Compose
services are locked down by default.

| Setting | Effect |
| --- | --- |
| `--read-only` + `--tmpfs /tmp` | Read-only root filesystem; only `/data` (volume) and `/tmp` (tmpfs) accept writes |
| `--cap-drop ALL` | No Linux capabilities |
| `--security-opt no-new-privileges` | No setuid/setgid escalation |
| `user: "10001:10001"` | Numeric, non-root uid/gid fixed in the image and Compose |
| `init: true` | A tiny init reaps orphans and forwards SIGTERM |
| `stop_grace_period: 30s` | The server finishes in-flight writes before exit |
| `ports: 127.0.0.1:8080:8080` | Loopback-only by default; `TATU_HOST_ADDR=0.0.0.0` publishes on the LAN |

The runtime base is distroless: there is no shell, no package manager and no
`apt` state. `docker exec … sh` fails by design; use `docker logs`.

## Health and logging

- `GET /healthz` returns the liveness answer plus the build identity:
  `{"status":"ok","version":"0.1.45","build":"5309ec3"}`. The version is the
  crate version in `Cargo.toml` (the release version), and the build is the
  commit the binary was compiled from — seven characters, the same short sha
  release tags use. The GUI footer renders both, and a probe that fails leaves
  the plain `TatuTime` branding rather than blocking the boot.
- Image builds pass the commit as the `TATU_BUILD` build arg
  (`docker build --build-arg TATU_BUILD=$(git rev-parse --short HEAD) .`);
  CI does this automatically. The builder context has no `.git`, so without the
  arg the binary reports `unknown`. The image `HEALTHCHECK` runs
  `tatu-time --health`, which probes `http://127.0.0.1:${TATU_PORT}/healthz`
  inside the container, so no `curl` or shell is needed.
- `RUST_LOG` controls the tracing filter; the default is `info`.
- `docker logs -f tatutime` is the primary debugging interface.
- Security-relevant events are appended to `<data>/audit.log` as JSON lines and
  rotated at 1 MiB with one previous generation. See [Security](security.md).

A single-instance guard holds `<data>/.server.lock`; never point two containers
at the same data directory. The second process refuses to start, because two
schedulers would fire every job twice.

## Background scheduler

An in-process scheduler runs the recurring jobs; no external cron is needed.

| Job | Cadence | What it does |
| --- | --- | --- |
| Reminders | daily | Pushes "no time logged today" notifications; the Friday "submit your timesheet" nudge stays off while the Approvals view is hidden (#16) |
| Recurring invoices | per schedule | Creates draft invoices from the configured recurring schedules; drafts still need an explicit issue |
| Budget alerts | daily | Checks project budget burn and raises notifications |
| Overdue email reminders | daily | Emails customers about issued, unpaid invoices past their due date, honouring `reminder_days` |

The last-run timestamps are persisted in `<data>/scheduler.json`, so a restart
does not re-fire a job that already ran. Work is idempotent from domain state;
a crash between a run and the state write costs at most one duplicate.

## Published images

CI publishes on every push to `main`:

```
192.168.2.252:3000/tatuhq/tatutime:latest
192.168.2.252:3000/tatuhq/tatutime:<version>
192.168.2.252:3000/tatuhq/tatutime:sha-<short-sha>
```

`:<version>` is the crate version in `Cargo.toml`, which is also the release
version and the `v<version>` git tag: pin it when you want the release, or the
`sha-`-prefixed tag when you want a fixed build. The image is published at
`192.168.2.252:3000/tatuhq/tatutime` as `:latest`, `:<version>` and
`:sha-<short>`; check the registry package visibility (a public package pulls
anonymously without credentials).

## Image facts

The image is defined by the [`Dockerfile`](../Dockerfile) and run by
[`docker-compose.yml`](../docker-compose.yml).

- Multi-stage build: a Rust `1.99.1` builder and a distroless
  `cc-debian13:nonroot` runtime. Both stages are pinned by digest.
- The GUI and the OpenAPI contract are embedded in the binary; there is no
  runtime build step and no CDN.
- The process runs as uid/gid `10001:10001`, listens on `8080` and exposes the
  data volume at `/data`.
- Dependencies compile in a cached layer, so a source or GUI edit rebuilds only
  this crate.
- The image size is not documented here; measure it on your own build with
  `docker image ls tatutime` if you need the number.

## Unraid

The canonical Unraid template and step-by-step runbook live in
[`deploy/unraid/README.md`](../deploy/unraid/README.md), with the template at
[`deploy/unraid/my-TatuTime.xml`](../deploy/unraid/my-TatuTime.xml). The
Unraid runbook adds platform-specific steps (flash-share import, uid 10001
permissions, the vault key, SMTP relay options and backups); use this page for
generic operations.

---

Last verified against TatuTime 0.1.41.

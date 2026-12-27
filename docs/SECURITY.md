# Security model

Drop Den is intended for trusted household LANs. It must not be exposed
directly to the public internet.

## Device identity and sessions

Device IDs are public identifiers, not credentials. Successful registration
returns a separate 256-bit random session token exactly once:

```txt
Authorization: Bearer <device-session-token>
```

Only a SHA-256 digest of the random token is stored in SQLite and memory.
Tokens are never returned by device lists, transfers, logs, or WebSocket
events. Removing a device revokes its session and download tickets and closes
its live connection.

Migration `005_device_session_tokens.sql` deliberately removes legacy devices,
messages, and transfers because older device IDs were usable as credentials.
After upgrade, every device must pair again. Orphaned legacy transfer files are
no longer removed automatically; see "Storage ownership".

## Storage ownership

`DROP_DEN_STORAGE_DIR` is operator input, so startup never assumes that
everything in it belongs to Drop Den. Cleanup deletes only what it can prove it
created:

- The storage directory holds a `.drop-den-storage` marker with a random root
  id. The marker is written only into an empty directory, or into a legacy
  directory in which every entry is a transfer the database already lists.
  Any other non-empty directory without a marker, a marker that is invalid or
  a symbolic link, a symlinked storage directory, the filesystem root, and a
  directory that contains the data directory or database are all refused. The
  server stops at startup and changes nothing.
- Each transfer directory has a record, `.drop-den-records/<transfer id>` in the
  storage directory, naming the root id and the transfer's UUID. Records sit
  beside transfer directories, never inside them, so a client-chosen filename
  cannot collide with one. Legacy adoption uses the database's full transfer
  list, read before expired or missing rows are pruned, and never touches
  payload files. The record also names the one payload file stored in that
  directory. Removal deletes only that file, then removes the directory only if
  it is empty; any other file or nested directory is preserved. An empty
  `.gitkeep`, as shipped in the repository's default `storage/transfers`, is
  ignored during adoption and never touched. Startup reconciliation and every regular removal (expiry,
  delete, device removal) delete only a direct, non-symlink child with a
  matching record. A UUID-looking directory, a `.download-*.zip` file or any
  other entry without that record is preserved, and startup logs how many
  were left in place (never their names).
- The legacy `inbox` directory in the data directory is no longer deleted. A
  warning asks the operator to remove it by hand.

Upgrading an existing installation: if the storage directory holds only
transfers the database lists, startup adopts it automatically and keeps every
file. If it also holds orphaned or unrelated entries, startup refuses with an
explanatory error and deletes nothing. Stop the server, move those entries to
another location (or delete them yourself once you have checked them), then
start it again. Alternatively point `DROP_DEN_STORAGE_DIR` at a new empty
directory; transfers in the old one are short-lived and are not carried over.

## Claiming the host role

The host is the machine running the server, so only that machine can claim the
host role. While no host exists (fresh install, or after a host reset), a
registration without a PIN is accepted only when the TCP peer address is
loopback. A request with no peer address counts as non-loopback.

Every other registration needs the current six-digit PIN. While no host exists,
non-loopback registrations are refused with `409 Conflict` and a JSON body
`{"code": "host_not_started", ...}`, even with a PIN; the web UI shows
"Waiting for the host to start the den". `GET /api/config` reports
`can_claim_host` so clients can show this before trying. A concurrent change of
host state during registration returns `409` with `"code": "host_changed"`.

On a packaged or headless install, the host claims the den by opening
`http://localhost` (or `http://127.0.0.1`) on the server machine. The desktop app
registers over loopback, so nothing changes for it. After a host reset, devices
that are already paired keep their sessions; only the host role returns to the
loopback-only claim.

The join PIN is Argon2-hashed in SQLite, kept in plaintext only in runtime
memory, rotated after each successful join, and rate-limited by source IP.

Registration is two phases. Phase one reads the host and PIN state with
short-lived reads and verifies the PIN on a blocking thread; no lock is held
while hashing, so authenticated requests are never stalled by a join. Phase two
commits under a membership lock that only registration, a host reset and a
desktop reset take (ordinary authenticated requests never do). Under that lock
the commit re-checks everything phase one observed: the host must still be the
same device (its id is the host's generation, so a join begun under an earlier
host is refused with `host_changed` even after the same machine claims the den
again) and the PIN hash must be unchanged. A PIN therefore cannot be spent
twice, and two simultaneous first registrations cannot both become host.

The device row and its host or PIN setting are written in one SQLite
transaction, and memory and events change only after it commits. A failed write
leaves no device in storage, memory or events, and a failed join does not spend
the PIN. The commit runs in its own task, so a client that disconnects mid-request
cannot split it between the database and memory. A reset waits for an in-flight
commit and then clears everything, so it cannot leave a late device or session
behind.

### Reverse proxies are unsupported

Behind a reverse proxy (nginx, Caddy, a tunnel, a container port-forward that
rewrites the source address) every client appears to connect from loopback, so
every device on the network could claim the host role. Drop Den ignores
`X-Forwarded-For` and similar headers in packaged and desktop modes and must not
be deployed behind a proxy.

The one exception is development mode (`DROP_DEN_MODE` unset or `development`),
where the Vite dev server proxies LAN requests from 127.0.0.1. There, and only
when the TCP peer is loopback, the rightmost `X-Forwarded-For` entry (appended by
the dev proxy, so it cannot be forged by the client) is used as the client
address; a malformed value is treated as non-loopback. Do not expose a
development-mode backend to untrusted networks.

`yarn desktop:dev` is the same situation in desktop mode: the dev server sits in
front of a sidecar that ignores forwarded headers, so it is started bound to
loopback only (`DROP_DEN_DEV_HOST=127.0.0.1`, see `docs/DEVELOPMENT.md`).

## Authorization

The backend is the authority for transfer access:

| Operation | Broadcast transfer | Targeted transfer |
| --- | --- | --- |
| List/inspect | Any registered device | Host, sender, or recipient |
| Download | Any registered device when available | Host, sender, or recipient after acceptance |
| Accept/reject | Not applicable | Recipient only while pending |
| Delete | Host or sender | Host or sender |
| Receive event | All registered devices | Host, sender, and recipient |

An inaccessible transfer normally returns `404` so its existence is not
disclosed. Absolute storage paths are backend-only fields and are omitted from
all serialized transfer payloads.

Host-only actions include den-wide settings, clearing all messages/transfers,
and host/reset maintenance.

## WebSockets and downloads

WebSockets authenticate during the handshake using:

```txt
Sec-WebSocket-Protocol: drop-den-v1, drop-den-auth.<session-token>
```

This avoids placing a long-lived token in a URL. Events are filtered by the
authenticated device. Revoked sessions are disconnected.

Browser and Android downloads use a five-minute, high-entropy, resource-scoped
ticket issued over an authenticated request. A ticket can download only one
transfer or the caller's currently visible ZIP selection. It is not a device
session and is revoked when the device is removed.

## Desktop trust boundary

`POST /api/transfers/upload-local-paths` is a privileged desktop capability. It
requires all of:

- desktop backend mode;
- a loopback TCP peer;
- the current host's bearer token.

Input paths are canonicalized and must resolve to readable regular files.
Directories, missing paths, oversized batches, and unsupported request shapes
are rejected. Browser and Android clients cannot obtain desktop filesystem
paths from `/api/config`; runtime paths are returned only to an authenticated
desktop host.

The Tauri endpoint is still HTTP on loopback rather than an unforgeable native
IPC capability. Malware or a hostile process already running as the same OS
user remains outside Drop Den's protection.

## Resource controls

Defaults can be changed with environment variables:

| Variable | Default |
| --- | ---: |
| `DROP_DEN_MAX_FILE_BYTES` | 1 GiB |
| `DROP_DEN_MAX_BATCH_BYTES` | 4 GiB |
| `DROP_DEN_MAX_STORAGE_BYTES` | 50 GiB |
| `DROP_DEN_MAX_FILES_PER_BATCH` | 50 |

Device names are limited to 64 characters, messages to 2,000 characters,
filenames to 180 safe ASCII characters, and MIME metadata to 128 characters.
Pairing is limited to 12 attempts per source IP per five minutes; uploads are
limited to 60 requests per device per minute.

Uploads stream to disk with size/storage checks. Individual downloads stream
from disk. ZIPs are built one file at a time into a temporary file and then
streamed; cancellation removes the temporary file. Disk-full failures return
`507 Insufficient Storage` where the operating system reports that condition.

The desktop wrapper retains at most five local log files of roughly 2 MiB
each. Support-report export is user initiated and sanitizes session tokens,
join PINs, download tickets, and configured local storage paths. Transfer
contents, message bodies, and filenames are not logged.

## Remaining limitations

- LAN HTTP does not encrypt session tokens in transit. A party able to sniff or
  alter the trusted LAN can steal a session. Public or hostile-network use
  requires TLS and a stronger deployment model.
- Files are not encrypted at rest.
- There are no user accounts, audit log, malware scan, or content inspection.
- A compromised host OS can read all den data.
- Rate limits are in-memory and reset with the backend.

These controls support a trusted-household beta, not an internet-facing public
service.

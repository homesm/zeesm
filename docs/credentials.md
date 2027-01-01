# Credential administration

zeesm uses independent scoped credentials for API clients and the optional web UI. The local administrator can issue, inspect, rotate and revoke them without restarting the daemon. All changes use the shared application actor and durable SQLite transaction. This interface does not start a separate identity service.

## Web UI sign-in

The web UI administrator signs in with a password. It is not configured in a file and has no default value.

1. **First start.** When the web UI is enabled and no password exists, the daemon creates a one-time setup code, such as `K7QD-9MXP-R2TA` (12 characters from a 32-symbol alphabet, 60 random bits). It is written to the service log (standard error, never the logs API) and to the mode-0600 file `setup-code` in the data directory, where an installer or host device page can display it. The daemon keeps only its SHA-256 hash in memory. A restart replaces the code while no password exists.
2. **First visit.** The sign-in page reports that no choice exists yet and asks for a new password of 10–128 characters. A visit from a loopback, private (RFC 1918), link-local or IPv6 unique-local address that names the gateway by IP address or as `localhost` needs no code, so a household owner on the same network simply chooses the password. A visit through a DNS name, or from any other source address, must also enter the setup code, because a web page can re-point its own name at the gateway (DNS rebinding) and send requests from the owner's browser that pass the Origin check; case, spaces and hyphens in it are ignored. The first successful choice wins atomically; after it, every reset needs a setup code. Success stores the password, deletes the code and its file, and opens a browser session. Docker port publishing, NAT and reverse proxies can make remote visitors appear local, so such deployments should complete the first setup before exposing the listener.
3. **Later visits.** The administrator signs in with the password. `GET /api/v1/session/setup` reports only whether a password exists and whether a setup code is active.
4. **Change.** **User settings → Administrator password** requires the current password and the session CSRF token. The change keeps the current browser signed in with a replacement session; other password sessions lose access at their next request.
5. **Open access.** The owner can instead choose **Open access without a password**, either with the setup code or in User settings with the current password. The web UI then opens administrator sessions without a sign-in step (`POST /api/v1/session/open`) and hides **Sign out**. Anyone who can reach the gateway's address gets full control, so the UI shows that warning wherever the choice is made, and the daemon logs a warning at every start. Settings can turn password sign-in back on without a current password. API, MCP and WebSocket clients still need API credentials, though any browser session obtained this way can use the API. Switching modes ends existing browser sessions.
6. **Lockout recovery.** `zeesm admin --socket /run/zeesm/api.sock setup-code` runs as root or the configured administrator UID and prints a new code that is valid for 30 minutes. It also replaces the `setup-code` file. Using it on the sign-in page sets a new password, or chooses open access, and ends existing browser sessions. TCP clients, including the administrator token, cannot issue setup codes.

The password is stored in the durable inventory as PBKDF2-HMAC-SHA256 with 600,000 rounds, a 16-byte random salt and a 32-byte output. Verification is constant-time. Derivation needs no working memory, and the API runs at most one derivation at a time outside the application actor. Password, setup-code and API-credential failures share the per-source and global failure budget. Setup and change events are recorded as `browser_password.setup` and `browser_password.change` operations without the password, salt or hash. Backups and archive restores exclude the password.

Password sessions use the same cookie, CSRF, lifetime, idle-timeout and at-execution authorization checks as token sessions. They bind to the password generation, not to an API token, so rotating the administrator API token does not end them, and changing the password does not affect API tokens. The password grants the administrator principal's permissions. With the web UI disabled, these routes return `404` and no setup code is created.

API credentials remain the access method for integrations such as MCP clients and scripts. They are managed under **User settings → Integrations**. A scoped user can still open the web UI with **Sign in with an API credential**.

## Bootstrap and recovery

Enable the protected Unix socket and run the CLI as the configured `api.administrator_uid` or root. TCP requests cannot bootstrap an administrator credential, including requests authenticated with an existing administrator token.

```sh
zeesm admin --socket /run/zeesm/api.sock bootstrap --output-token /secure/location/zeesm-admin.token
```

The daemon generates 256 random bits, returns the hexadecimal secret once to this local client, and persists only its SHA-256 hash. The CLI reserves a new mode-0600 file before requesting the change, writes and syncs the token there, and prints public metadata. An existing destination file prevents the change. A private output file avoids printing a token into terminal transcripts; it remains the administrator's responsibility to provision the intended client securely.

Bootstrap starts at revision `0`. The local CLI reads the current revision through the protected bootstrap route before submitting the change; `--expected-revision` can enforce an explicitly reviewed revision. A concurrent change causes a revision conflict. Root can use the bootstrap endpoint even if the ordinary Unix peer mapping is restricted. The configured administrator UID retains local bootstrap authority when its API token expires. Ordinary API and queued radio work still obey that token expiry. Unknown Unix peers are denied. A deployment without a provisioned or managed administrator token must expose its protected Unix bootstrap socket; loopback TCP never becomes anonymously accessible.

Provisioned `api.token_file` and `api.credentials` remain supported. Once a principal has a managed credential, its managed record overrides the provisioned token for that principal, including after restart. Removing a managed record by editing storage is unsupported. Keep configured credential files valid or remove their configuration references deliberately.

A configured credential (`[[api.credentials]]`) whose scopes still list `confirm` fails configuration validation with a message naming that scope; remove it from the file. Managed credentials are migrated when the database opens with storage schema 13: `confirm` is dropped from their scopes, and a managed credential that held only `confirm` is removed, because it would grant nothing.

## Issuance and grants

The administrator uses `POST /api/v1/credentials`, the optional **Credentials** UI screen, or:

```sh
zeesm admin --socket /run/zeesm/api.sock issue --request client-grants.json --output-token /secure/location/client.token
```

The JSON document contains a `principal`, `scopes`, optional `networks` and `resources` UUID arrays, and optional RFC3339 `expires_at`. The CLI supplies an admission request ID and deadline when omitted. The HTTP contract requires both fields. The executable OpenAPI schema is available at `/api/v1/schema`.

API credential principal names contain 1–64 ASCII letters, digits, underscores or hyphens. `admin` and `mqtt` are reserved. A principal has one current credential generation; rotation preserves its identity. Issuance accepts the seven permission scopes `read`, `control`, `network.manage`, `profiles.manage`, `configuration.manage`, `backup.manage` and `diagnostics`; [dangerous actions](administration.md) need no scope of their own. Empty network/resource arrays permit all networks/resources within the other grant constraints. Resource restrictions remain in force across all application commands and streams. Only the actual administrator can issue or rotate credentials; assigning `configuration.manage` does not grant that authority. Optional [MCP HTTP subjects](mcp.md) use a separate issuer-derived identity and cannot be provisioned through this credential interface.

Limits are 64 client principals plus the administrator, seven unique scopes, four unique network IDs and 1,000 unique resource IDs per credential. Provisioned credentials, managed credentials and enabled MCP HTTP subjects jointly share the 64-principal and 4,000-resource-grant limits. Replaced provisioned grants count only once. Startup rejects an over-budget configuration; issuance rejects an over-budget change before committing it. These limits bound grant storage, authorization scans and the public metadata response.

## Rotation and revocation

`POST /api/v1/credentials/{principal}/rotate` requires `expected_revision` and returns a new secret once. The principal's permission grants remain unchanged. `expires_at` replaces the expiry; `clear_expiry: true` removes it; omitting both preserves it. An expired credential requires an explicit future expiry or removal of expiry. Rotation can recover a revoked principal. Administrator rotation uses the local bootstrap command.

```sh
zeesm admin --socket /run/zeesm/api.sock rotate client-name --expected-revision 1 --output-token /secure/location/replacement.token
```

`POST /api/v1/credentials/{principal}/revoke` retains the existing scoped `configuration.manage` authorization and durable revocation behavior. The administrator credential cannot be revoked through that endpoint. The UI shows a review step before rotation or revocation.

Browser sessions and WebSocket/API work bind to the credential generation that authenticated them. The application validates this generation, expiry and current authorization at execution, so a request already waiting in the actor queue cannot bypass rotation. Old cookies and WebSocket commands lose access. Native WebSocket snapshot pages recheck authority during delivery; idle connections recheck on their 30-second heartbeat. Data already sent to a client cannot be recalled.

Rotation atomically commits the new hash, public audit record and cancellation of that principal's queued radio work. Work already transmitted retains its normal outcome semantics. Durable command retries under the replacement token preserve the original principal and operation identity, preventing a second physical actuation. A failed storage transaction leaves the previous token and queued work unchanged.

## Receipts, secrets and inspection

Issue, rotate and bootstrap requests use principal-scoped idempotency IDs and an admission deadline no more than 60 seconds ahead. A successful first response contains `operation_id`, public `credential`, `secret_available: true` and `token`. Repeating the same request returns the original operation and public credential metadata with `secret_available: false`; it cannot retrieve the token. A conflicting payload under the same request ID is rejected.

If a successful response or private output file is lost, inspect the current revision and explicitly rotate to obtain a replacement. No secret is reconstructed from its hash. Audit records contain the principal and public metadata, never the token or token hash.

`GET /api/v1/credentials` and `GET /api/v1/credentials/{principal}` require administrator authority and return public grants, revision, source, expiry and revocation state. The CLI equivalent is `zeesm admin list`. The metadata list is bounded to 65 entries. API responses use `Cache-Control: no-store`.

The optional UI loads its User settings screen and credential list on demand. Secrets remain in the current component's memory, are cleared on navigation or explicit dismissal, and never enter localStorage/sessionStorage. A changed or expired browser credential returns the user to the connection screen. Provision client tokens into protected storage; use TLS for remote access as specified in [Security](security.md).

## Verification

A daemon/emulator test covers the web UI disabled case, private setup-code file creation, status without disclosure, wrong and reused codes, weak passwords, cross-origin rejection, separator-insensitive codes, restart persistence, password and CSRF checks for a change, ending other password sessions, independence from the API token, secret-free storage and audit records, local recovery through the CLI, TCP rejection of setup-code issuance and the shared failure budget. A Chromium workflow covers setup, wrong code, mismatched password confirmation, password sign-in, Settings change with a second browser losing access, recovery and API-credential sign-in at mobile width.

Process tests exercise scoped issuance, secret-free metadata/audits/storage, duplicate requests, current-revision checks, expiry renewal, failed-transaction rollback, queued cancellation, browser/WebSocket invalidation, restart persistence, provisioned-token replacement, combined grant quotas and tokenless local bootstrap. Browser tests cover administration, secret dismissal/navigation, mobile width and an open scoped session losing access after rotation. Independent OpenAPI validation checks credential schemas and live receipts alongside existing command contracts. See [Implementation status](implementation-status.md) for the latest executed results and remaining product obligations.

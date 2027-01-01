# epiCradle rollout and recovery

Before deployment, verify [native isolation](SANDBOX.md#check-native-isolation) under the account that will run epiCradle. The checks here cover local operation. A multi-tenant deployment needs separate host isolation, authentication, key management, backups and audit retention.

## Preparing a binary release

1. Write release notes in `docs/releases/vX.Y.Z.md` for the workspace version. The tag build requires a nonempty file and uses it for the draft and the extracted archive. From a fresh checkout, run `python3 scripts/package.py --check-notices`. This checks the locked dependency graph for paths outside the repository and missing license texts. Build with `cargo build --release --locked -p epicradle` and run `python3 scripts/package.py --require-sandbox --output-dir dist/release` with Python 3.12 or later to test the extracted archive on the build host.
2. Check that `git remote -v` identifies the intended public repository. Review tracked files and commit history for sensitive material before the first push. Enable private vulnerability reporting on the public repository and verify that [reporting instructions](../SECURITY.md) match the available channel. Run the [CI workflow](../.github/workflows/ci.yml) on the release commit. Review [dependency constraints and advisories](../vendor/README.md#checking-for-updates). Check the four native builds, voice jobs, minimum Rust version, audits and verification jobs. Branch builds produce unsigned development artifacts.
3. Before tagging, restrict the GitHub `macos-release` environment to approved release tags and configure the six Apple secrets listed in the signing step. Verify that the workflow can write release drafts. The tag must match the workspace version prefixed with `v`, such as `v0.1.0`.
4. On a matching tag push, verification, minimum-toolchain, audit and voice jobs must pass before packaging, signing and notarization begin. Once the workflow succeeds, review the draft notes and confirm the draft contains a tarball and matching SHA-256 file for each target in the [archive table](../README.md#binary-archives). Publish the reviewed draft manually. Avoid uploading files from an old local `dist/` directory. Only the four verified CI archive pairs belong in the draft. GitHub supplies the source archive for the tag.

### Recover macOS signing for an existing release

If a release already exists and its macOS binaries are missing, use the **Notarize a verified macOS build** workflow on `main`. Supply the existing tag and the numeric ID of a successful push to `main` that built the same commit. The original Actions artifacts must still be available. The workflow checks the commit and archive checksums, signs the original executables, requires Apple acceptance and probes the repackaged binaries. It leaves the public release unchanged.

Download the resulting artifacts, verify the checksums and run `codesign --verify --strict --check-notarization` on each extracted executable on macOS. Attach only the missing archives and checksums to the existing release and update the platform notes. Keep the tag fixed.

## Moving from a pre-release Cradle build

The executable and Cargo package are now `epicradle`. The default data directory is `~/.epicradle`, project files live under `.epicradle/`, and environment variables use `EPICRADLE_`. There is no automatic import. Other tools also use the old command and directory names.

1. Stop any old daemons and back up your own data. Leave unrelated installations alone. Update shell aliases, editor commands, service definitions and CI variables. For example, change `CRADLE_HOME` to `EPICRADLE_HOME` and point it at a new directory.
2. Run `epicradle init` in each project where you want starter files. Compare your old instructions and settings against the new files. Copy only the settings, skills and policies you recognize. Review paths in hooks and MCP definitions before enabling them. Shared `AGENTS.md` and `CLAUDE.md` files can stay in place.
3. Re-enter provider keys using the new installation. Saved provider keys use the `dev.epicradle.credentials` keyring service. Keep the old data and credentials available if you need to revisit pre-release sessions. Copying an old database alone cannot transfer keyring entries or guarantee that session history will replay.
4. Run `epicradle config show`, `epicradle inspect context` and `epicradle doctor --require-sandbox` before resuming work. Review trust decisions and folder grants in the new installation.

## Before an upgrade

1. Stop writers, including daemons and managed workers. Back up the workspace, Git metadata, the complete SQLite data directory including WAL sidecars, the transaction journal and the blob store as one recovery point. Confirm the copy opens in isolation. Keep the prior binary with its own pre-upgrade data. Webhook, channel and mesh secrets live in the OS keyring when one is usable, so the data directory alone does not hold them; see [stored secrets](#stored-secrets).
2. Use a [verified release archive](../README.md#binary-archives) or build from source with Rust 1.101 or later and the committed lockfile. For source builds only, run `cargo fetch --locked` to prepare the [pinned dependencies](../vendor/README.md) before working offline. Build the CLI and daemon together. Older daemons may discard turn options and older readers may reject new event variants.
3. Start against a copy first. Schema 8 adds the attempt ledger and uses full WAL synchronization. Run `epicradle doctor` to verify every retained session chain. The time this takes depends on retained history. Some schema 6 databases already contain the hash column and still have older sessions with no hashes. On the first upgrade from a legacy store, epiCradle validates the sequence and event identities of wholly unhashed sessions, computes their hashes and records the migration in `schema_meta`. Existing hashes must verify. On the first open after the scrub was added, epiCradle also replaces any `webhook_secret` that an older build stored in a `schedule_create` call with `[redacted]`. The hashes of the affected sessions are rebuilt from the first changed event, once, and recorded in `schema_meta`. A session whose chain does not verify is left as it is and the scrub tries it again at the next open. A partially hashed chain, missing sequence or invalid event stops the migration and rolls back the upgrade. The initial head records what was present at migration. History before that boundary has no independent attestation.
4. On an integrity error, preserve the files, stop writes and investigate the first affected session and sequence. Restore a known-good matching database and CAS copy. Never reseal missing hashes just to allow startup. To roll back, restore the original data and binary together. A database-local head can detect accidental tail loss. An administrator with control of the whole database can rewrite both. For independent evidence, retain signed session heads outside the host under separate access control.
5. Run the checks below on clean Linux and macOS hosts, then exercise an approved provider with a disposable low-budget account. Confirm provider usage against the account statement before enabling paid automation.

## Restore rehearsal

Run `just recovery` or `TMPDIR=/tmp cargo test --locked -p epicradle --test recovery` to exercise the procedure on disposable data. For deployment, rehearse on a separate host with a copy of your own backup. Keep the original backup sealed. Opening the copy can migrate older schemas and clean up stale temporary files.

1. Restore the workspace, repository metadata, journals and matching data directories from the same point in time. Keep writers stopped and use the original physical paths for journal recovery. Keep each service identity's stores, journals and writable caches separate.
2. For each event store, run `epicradle --workspace /path/to/project --data-dir /path/to/restored-data doctor --verify-blobs --json`. Repeat for each web project store. Require a successful exit, `event_store_ok`, `cas_ok` and a populated `storage.blob_verification` report. Check its counts against the source inventory. If the event store cannot be verified, the blob check is skipped and the command fails.
3. The scan hashes retained CAS files with bounded buffers and follows checkpoint manifests, recorded file versions, request pins, image attachments, stored output, compaction projections, artifacts and swarm patches. It stops at the first blob error. It does not verify Git object availability, OS keyring entries, external provider data or transaction receipts. Check those separately. A database and all its matching blobs can still be older than the intended recovery point.
4. Resume a retained session, compare its history to the last known event, preview a checkpoint, restore a changed file and undo that restore with its safety checkpoint. Verify representative raw bytes, Unix modes and journal receipts. Record elapsed recovery time and the last recovered event against your recovery objectives.
5. Run `epicradle doctor --require-sandbox --json` under the real service identity. On an isolated test host run `just native` for the extra integration tests. The loopback test compares allowed and denied access to one disposable listener. The directory test switches write access between two temporary Cargo cache folders, verifying that each sibling remains read-only. Neither contacts an external service.

### Recovery evidence

Inventory the retained checkpoint refs with `git for-each-ref --format='%(refname) %(objectname)' refs/epicradle/checkpoints` at backup and after restore. Compare both inventories and run `git fsck --full` on the restored repository. For each Git checkpoint in the recovery window, verify the recorded tree with `git cat-file -e "$TREE_OID^{tree}"`. epiCradle keeps up to 200 checkpoint refs per repository. Older events can outlive their objects. Preserve a separate backup before ref pruning or garbage collection if the recovery window demands more history. A branch-only copy can omit these refs.

For each restored service account, compare the last event and receipt IDs against a separately retained inventory. Record the backup timestamp, latest recovered write, elapsed restore time and allowed data loss and downtime. Check that another service identity cannot read the restored store or write its journal, workspace or caches. Reissue missing keyring entries before resuming jobs. The isolated test below exercises registration, rotation and deletion with a random service name. It may prompt for keyring access. It cannot verify the presence of production entries.

```sh
cargo test --locked -p epicradle-storage --test real_keyring -- --ignored
```

## Operational boundaries

| Area | Current behavior and required checks |
|---|---|
| Workspace recovery | Git uses a temporary index and materializes changed files into scratch space. CAS distinguishes captured and excluded paths. Legacy manifests preserve unlisted paths. Files over 8 MiB are excluded from CAS snapshots. Both backends preserve `.epicradle/state` during rewind, including restores from older checkpoints. Back up that directory separately if you need handoffs or task logs. Ignored paths can change visibility when Git ignore rules change. |
| Apply and rewind | TurboEdit journals Git and CAS restore, legacy rewind, harness changes, patches, and native regular-file writes, edits, copies, moves and deletions. Directory operations and arbitrary commands remain outside this contract. Readers can observe intermediate states. Stop competing writers before restore. |
| Checkpoint availability | Pre-turn capture runs on the blocking pool with eight permits. It is best effort. Verify the checkpoint event exists before relying on it. Keep the data directory outside the workspace and ensure room for scratch materializations, backups and the CAS. |
| Outside folders | Inspect [cache and read settings](SANDBOX.md) using `epicradle sandbox list --json` under the service account. Review `roots`, `grants`, `denied` and `problems`. Extra write roots can change shared build inputs. Give mutually untrusted projects separate caches. Removing a grant affects future launches. Stop already-running jobs separately. |
| Shell and hooks | Test the [selected launcher](PROVIDERS.md) under the actual service account. The native default requires Seatbelt on macOS or bubblewrap on Linux. `epicradle doctor --require-sandbox --json` exercises workspace-write and read-only execution in a disposable directory. Check `sandbox_ready` and `sandbox_error`. The check does not probe outbound network access. Foreground commands, hooks, background jobs and schedule predicates require isolation. Predicates run read-only. Unsupported domain allowlists are rejected. Foreground output retains up to 1 MiB per stream plus a truncation notice. Explicit unrestricted operation is incompatible with strict mode or network denial. |
| Background jobs | The manager admits eight running processes and trims retained history to 64 exited jobs on admission. The last 64 KiB of combined output are retained per job. Stdin times out after five seconds and may have partially delivered input. Exiting the group leader triggers cleanup of remaining members of its process group. |
| Host extensions | Trusted MCP servers, Git, language servers and providers require separate host controls. Limit explicit server environment grants and use a dedicated account with restricted filesystem and network access. Credential masks cover selected paths. The shell's read access extends beyond the workspace. |
| Harness | Discovery limits are 16 levels, 4,096 entries, 2 MiB per file and 16 MiB in aggregate. Context character counts use Unicode scalars. The [generated registry](CAPABILITIES.md) lists command hooks, tools and offline checks. Unsupported hook configurations fail validation. |
| Concurrency and tools | Use one owning kernel per session. Overlapping submissions are rejected. Parallel batches are bounded and authorized before starting. Reusing a tool request ID within a session is rejected. A cancelled or failed turn can leave an uncertain external effect. Inspect requested calls without successful outcomes before retrying. Process death can prevent final events. |
| History | Conversation rewind returns a new session ID. File rewind checks the latest recorded after-image for legacy snapshots. Compaction stores a versioned projection of spend, limits and trust state. An unavailable projection falls back to replay. Filesystem rollback and SQLite logging are separate operations. |
| Completion | Treat failure, cancellation, token limits, budget exhaustion and step exhaustion as distinct outcomes. The default is 100 tool-using steps per turn, configurable through `max_steps` in global settings. A stream ending without a terminal message fails. Swarm cancellation and worker failures reconcile unfinished nodes. |
| Billing | Titles are local. The built-in ConnectLLM hub checks session and applicable rolling crewmate dollar limits before each routed chat attempt. Actual charges can exceed estimates. Use the [reconciliation procedure](#connectllm-accounting) for partial, estimated or missing charges. |
| Evolution | A change is accepted only when `--mode probe` measured the workspace checks as better; text the change adds about itself earns nothing, and without a probe nothing is accepted or applied. To assess task improvement, run baseline and candidate in separate disposable checkouts against identical held-out tasks, model versions and spending limits. Compare task correctness, cost and latency. Reject regressions and retain the previous harness for rollback. |

## Trust and task approvals

After upgrading, run `epicradle doctor --json` and review `warnings` and `policy.trust_note`. A changed plugin manifest now resets workspace trust. A trust snapshot requires regular files up to 8 MiB each and 32 MiB in total, without symlinks, and at most 512 entries each under `.epicradle/scripts` and directly under `.epicradle/plugins`. Plugin discovery examines the first 128 folders in name order and reports any overflow. The manifest parser accepts at most 64 KiB per file. Inspect requested capabilities with `epicradle plugins --check`.

Trust writers use a sibling lock file and replace `trust.json` atomically. A running kernel checks for revoked approval when it checks workspace trust. Reopen the workspace to pick up approvals and configuration loaded by another process. Stop active work before changing policy. A change to trust does not recall a command that already started.

Task grants now identify the full definition and invocation, including arguments and folder. Old entries may remain visible in `epicradle grants list`. The next invocation needs a new grant. Destructive tasks and networked runs still require approval each time.

## Isolated workers and upgrades

Before upgrading, finish or export pending work in older managed checkouts. A new managed checkout records its physical path in `epicradle-managed-v1` in the repository’s Git worktree metadata. Reuse and removal require a matching record and a valid Git link back to the checkout. Older, moved or partially initialized checkouts need manual review. Preserve any edits there and create a fresh task checkout. epiCradle will leave those directories in place. Git locks and removal errors are respected.

Isolated missions, swarm workers and task turns require a working Git checkout with a commit. If worktree setup fails, the isolated operation fails before running a worker turn in the primary workspace. Treat the repository and its Git metadata as trusted host inputs.

Isolated workers (`epicradle swarm run --isolated`, isolated missions) each get a temporary worktree in `epicradle-worktrees/` inside the repository's Git directory, so it sits on the same disk as the repository. Each worktree starts from `HEAD` plus your uncommitted changes: edits, deletions and new files that Git does not ignore. Ignored files such as `.env` are never copied. The patch a worker produces covers only what the worker changed on top of that starting point.

To save a cold build, epiCradle clones `target`, `node_modules`, `.venv` and similar untracked folders into each worktree, in parallel, with copy-on-write clones. It never makes a full byte copy: when the repository is on a disk that cannot clone files (for example exFAT, or a network disk), the clone is skipped, the log says so, and the worker builds from scratch.

A worktree records the process that owns it. If epiCradle crashes, the next isolated run removes worktrees whose process is gone and prunes their Git records. epiCradle keeps worktrees if the owner PID exists, including a reused PID, or the OS cannot establish whether the process is gone. It also preserves nonempty checkouts if Git refuses removal. Only folders named `epicradle-wt-*` in `epicradle-worktrees/` are touched.

## Daemon transports

| Transport | Protection |
| --- | --- |
| Unix socket (`epicradle daemon`) | Owner-only (`0600`) from creation, inside a private staging directory. Only the daemon's own user (or root) is served. A live daemon on the same path is never replaced; a stale socket file is. |
| SSH stdio (`--attach ssh://...`) | One persistent `ssh ... epicradle daemon --stdio` child serves the whole connection. |
| TCP (`epicradle daemon --tcp ADDR`) | Every peer must present the mesh token, once per connection, before any other method. Without `--auth-token` the daemon generates one, even on loopback, and writes it (owner-only) to `daemon-tcp.token` in the data directory. `--attach tcp://127.0.0.1:PORT` finds it there. A token for this machine is never sent to a remote host. |

Every transport carries one persistent connection per client: requests, events, cancel and approvals share it. If it drops, calls in flight fail with a transport error, and the client reconnects in the background, waiting 250 ms after the first failed attempt and doubling up to 10 s. The next call also reconnects. Events emitted while the client is disconnected are not replayed on the live stream; read them back from the session history. The client detects a dead peer two ways. TCP connections use OS keepalive (the first probe after 30 s idle, then every 10 s). Every transport also uses an application ping: after 20 s of silence the client sends `daemon/ping`, and a connection that does not answer within 20 s is closed and reopened. A daemon that predates the ping still counts as alive when it answers with an error. If the client drops a turn, swarm or delegation call before it finishes, it sends `daemon/cancel_request` with that request's id, which cancels that one request (and so its turn) and nothing else; an id that has finished or is unknown is ignored. A caller that cancels on purpose still uses `session/cancel`. A connection accepts 64 long requests at once; cancel, approve and ping have their own pool of 32 (`daemon/cancel_request` is answered at once and uses neither), so a full connection can still be cancelled. An error reply that names no request (for example a daemon parse error) closes the connection, so waiting calls fail at once. One event line may be up to 512 MiB. A client from this release needs a daemon from the same release, as it opens Unix and TCP connections with `daemon/mux`; older one-request clients are still served. Build and upgrade the CLI and daemon together. A client that meets an older daemon (one that does not know `daemon/mux`, or names a lower `protocol` in its answer) stops at once with an error that says the daemon is older and must be restarted from the new version; it does not retry.

The TCP transport is not encrypted. The token and all traffic cross the network in clear text on a non-loopback address, so `epicradle daemon --tcp` refuses to bind one unless you pass `--allow-cleartext-remote`. Use that flag only on a network you already trust, such as a Tailscale or VPN interface. Otherwise bind loopback and tunnel with SSH. A non-loopback bind also needs an explicit `--auth-token`.

Daemon errors carry a stable `error_code` (`method_not_found`, `invalid_params`, `policy_denied`, `unauthorized`, `cancelled`, `conflict`, `busy`, `parse_error`, `internal`) next to the human-readable `error` text. Older clients that read only `error` keep working.

## Stored secrets

Webhook secrets, channel signing secrets and mesh node tokens are kept in the OS keyring (service `dev.epicradle.secrets`) when one is usable. The database holds a marker in their place. The first start after upgrading moves existing values out of `events.db`; on macOS this can show a Keychain prompt. SQLite secure delete is on, and the WAL is truncated after a move, so the old plaintext is overwritten. If another process is reading the database at that moment, the truncate waits for the next start, which retries it until it succeeds. Copies made before the upgrade, including backups, still contain it.

Secure delete only covers space freed after it was turned on. Space freed by earlier updates and deletes (before the upgrade) can still hold old secret values. epiCradle does not run a `VACUUM` at start, because that rewrites the whole database and is slow on large stores. To clear that space, stop epiCradle and the daemon, then run `sqlite3 events.db 'VACUUM;'` on the data directory's database. Make a backup first: `VACUUM` needs free disk space about the size of the database.

The keyring is not used when `EPICRADLE_DISABLE_KEYRING=1` is set, when the data directory is under the system temporary directory, or when the keyring returns an error. Those values stay in the database column, which is owner-only.

Entries are named by a random store id kept in the database, so moving or renaming the data directory keeps its secrets. A restored or copied database on another machine has no keyring entries: affected schedules, channels and mesh nodes fail with a "missing from the OS keyring" error until their secrets are registered again. Copies on the same machine share entries, so deleting a record in one removes the secret the other copy uses. Record how to re-issue each secret alongside your backups.

## ConnectLLM accounting

epiCradle assigns one request ID per model call. ConnectLLM quotes each routed attempt separately, including retries and failover. A bounded worker commits the quote to SQLite before approving dispatch. A full queue, admission timeout or unavailable database prevents dispatch. The SDK can retry eligible failures before the first streamed event. A retry may incur a second charge. Request IDs do not guarantee provider idempotency.

The session meter and admission checks use the latest revision per attempt plus any legacy charges. Receipts carry usage and price evidence. Keep model and endpoint identifiers free of secrets. Historical budget events, exported traces and existing forks keep the values they recorded. The attempt ledger is separate from the event hash chain. Protect and back up the full database.

1. Run these commands locally against the owning data directory. Stop affected writers before reconciling a hold. A live attempt can still deliver a terminal receipt.
2. List unresolved records. Revision zero is a reservation with no terminal receipt. Dropping a stream still allows settlement, but a process crash can leave the original hold in place. Estimated, partial and unknown receipts remain open. An unpriced attempt with no known amount blocks further capped admissions in that budget window.
3. Match the provider request ID, endpoint, model and time against verified billing evidence. Leave uncertain amounts open. Never assume a timeout implies zero cost.
4. Supply the current revision and the full final amount in integer microdollars. One dollar equals 1,000,000 microdollars. A stale revision fails. A confirmed orphan reservation uses the dropped outcome because the original terminal status is unavailable. Run the listing again to verify the new revision.

```sh
epicradle sessions attempts "$SESSION" --unresolved
epicradle sessions confirm-attempt "$SESSION" "$ATTEMPT" --revision "$REVISION" --microdollars "$VERIFIED_AMOUNT"
epicradle sessions attempts "$SESSION"
```

Use the hub, named constructors, `from_builder` or `from_builder_smart` for session receipts. Prebuilt clients retain their own accounting and capped calls keep retries disabled. Raw SDK calls lack a session registration. Use the managed provider for chat. Custom providers and retries internal to third-party adapters may have only kernel-level metering. This integration covers routed chat. There is no automatic provider billing lookup. Corrections affect epiCradle's ledger and leave any process-local SDK aggregate unchanged.

## TurboEdit recovery

epiCradle uses the [TurboEdit workspace library](../vendor/README.md#transaction-locks) on macOS and Linux. Each physical workspace path selects a private journal by its BLAKE3 hash. The default base is `~/.epicradle/transactions`. Workspaces under the OS temporary directory default to a per-user base in that directory. Set `EPICRADLE_JOURNAL_DIR` to an absolute, physical directory to override either location. Use a trusted directory owned by the service account with mode 0700 on the same local filesystem as the workspace, outside the workspace. The filesystem must support exclusive renames and directory sync. Use persistent storage for production. Keep the same workspace path and journal location across restarts.

1. The caller records an operation ID in a synced pending file. TurboEdit prepares verified payloads and checks the expected digest or absence before publishing commit intent. A conflicting writer or unavailable storage can block a batch.
2. On reopening a harness or before further checkpoint work, epiCradle reconciles the pending ID under a writer lock. Prepared work stays unapplied. Committing work rolls forward from the journal without fetching the original CAS. Committed work returns its prior receipt and leaves later user edits alone.
3. epiCradle saves a per-ID JSON receipt containing the status and verified changes before clearing the marker. If recovery fails, stop writers, preserve the journal and workspace, resolve conflicts or disk pressure and reopen with the same configuration. Never clear the pending marker to bypass a failure. Check receipts against session events before retrying any operation, since a crash can occur between commit and SQLite logging.
4. Retain journals until receipts and audit records have been reconciled. There is no automatic retention policy. Symlinks, multiply linked files and unsupported permission modes are rejected. CAS checkpoints preserve raw bytes and ordinary Unix permissions. Older manifests may lack modes. Ownership, ACLs and extended attributes are outside the library's scope.

For [sibling edits](GUIDE.md#working-across-sibling-repositories), keep the sibling’s own journal and the initiating chat’s CAS and event log. Sibling snapshots store the absolute file path and the root’s device and inode. A replacement checkout, even with matching file contents, is not the original undo target. Do not rebind old events by editing the database. Inspect the original checkout and reconcile its receipts. Read-only sibling inspection does not open a writer transaction. A later authorized mutation or undo may recover pending work for that checkout before staging a new operation. No commit spans two repositories.

## Verification

Run from the repository root. The CI matrix uses native macOS and Linux runners and installs bubblewrap and D-Bus development headers on Linux. Docker is optional. Run `doctor` under the same account and outer sandbox as the service. Without `--require-sandbox`, diagnostics still print when the probe fails.

```sh
cargo +1.101.0 check --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-fail-fast
cargo doc --workspace --no-deps --locked
cargo run --locked -p epicradle-runtime --example capabilities | diff -u docs/CAPABILITIES.md -
cargo run --locked -p epicradle -- eval --json
cargo run --locked -p epicradle -- doctor --json --require-sandbox
cargo test --locked -p epicradle-sandbox --test argv_runs -- --ignored
cargo audit --deny yanked
cargo run --release --locked -p epicradle-runtime --example turn_latency
cargo run --release --locked -p epicradle-runtime --example checkpoint_latency
```

### Deployment acceptance

Run `cargo fetch --locked` once, then `just native` with Python 3 and Just on PATH. It uses a disposable store and attempts each check even when another fails. Hosted CI runs the same checks with `python3 scripts/native.py --hosted` so Cargo can fetch dependencies. A service account still needs its own strict doctor run against the deployed configuration. For the selected transport, confirm that an authorized client can reconnect, a missing or wrong token is refused where tokens are required, and unrelated identities cannot open the service socket. Record the binding, encryption boundary and identity used without storing credentials.

Use the release examples above for capacity checks. Set positive integer environment variables before running the commands. The defaults reproduce the local fixtures. Unset limits measure only. Any exceeded limit fails the example. Choose limits from the deployment's service objectives before collecting results.

| Variable under `EPICRADLE_BENCH_` | Meaning |
| --- | --- |
| `SESSIONS` | One concurrency level for the turn benchmark. Defaults to a sweep of 1, 10 and 50. |
| `FILES`, `BYTES` | Checkpoint fixture count and bytes per file. Defaults to 2,048 and 16,384. Maximum file size is 8 MiB. |
| `MAX_DISPATCH_P95_US`, `MAX_CANCEL_P95_US`, `MAX_STORE_WAIT_P95_US`, `MAX_CHECKPOINT_P95_US` | Turn benchmark limits in microseconds at each concurrency. |
| `MAX_RSS_KIB` | Turn process peak memory in KiB on Unix. Use a separate process per concurrency for independent peaks. |
| `MAX_CAS_FIRST_US`, `MAX_CAS_UNCHANGED_P50_US`, `MAX_CAS_EDIT_P50_US` | Cold and median repeat capture limits in microseconds. Replace `CAS` with `GIT` for the Git limits. |

For live billing, use a controlled project with a provider-side cap and a separate epiCradle budget. Record the starting statement, send a small streamed request, cancel a second stream and compare each attempt with the settled statement using the reconciliation procedure above. Include any retries. Confirm that an over-budget request is refused before dispatch. Keep unresolved charges open until verified.

For wider UI rollout, repeat project switching, trust rejection, approval resolution, Settings and disconnect/reconnect on a physical touch device and with a desktop screen reader. Verify spoken dialog titles, one announcement per state change, forward and reverse focus order, visible focus after updates, Escape return and access at zoom. Record device, browser, assistive technology, versions and any unreachable action.

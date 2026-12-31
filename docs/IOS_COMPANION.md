# epiCradle for iPhone and iPad

**Product and engineering proposal · Epistates, Inc. · Not yet implemented**

> Leave the computer running. Take the conversation, the evidence, and the decisions with you.

The phone should be the best place to answer **What changed? What needs me? Can I leave it running?** The Mac, Linux workstation, or managed runner remains the source of truth. It owns the checkout, models, credentials, policy, tools, checkpoints, and durable history. No cloud account, public daemon port, or duplicate checkout should be required to connect two personal devices.

## The first five minutes

1. On the computer, open **Devices → Pair iPhone**. Select the projects to share. The default is view-only. epiCradle displays a short-lived QR code.
2. On the phone, scan the code, compare the device names and verification phrase on both screens, and confirm locally on the computer. Enable notifications separately.
3. Leave home Wi-Fi. The phone reconnects on cellular and scrolls to the first unseen change without duplicating messages. A small **Live** indicator opens connection details; the transport is not a setup task.
4. A reviewer finds a regression. A notification says **epiCradle needs a decision**. Unlock the phone to see the failing assertion, the proposed fix, the exact repository and the check the worker wants to run.
5. Tap **Allow once** if authorized. The Mac independently validates the decision, executes within its sandbox, and returns a receipt. Tap **Continue on Mac** to open the same session, turn, and diff hunk. No transcript copy or new model call.

If the Mac sleeps at step 4, show **Last updated 14:32 · Host unavailable**. The phone can draft a reply, but it cannot approve a stale request or pretend a stop succeeded.

## Product surface

| Destination | Default view | Important details |
| --- | --- | --- |
| **Inbox** | Decisions, blockers, failures, then finished work across paired hosts | Distinguish a question from permission to act. Group related requests without bulk approval. Show owner, repo and expiry. |
| **Sessions** | Recent and active conversations, grouped by host and project | Stream replies, expand a worker tree, view checklist progress, interrupt a turn, send a follow-up, see time and spend. |
| **Changes** | What changed since my last review | Repository → file → hunk. Inline by default, side-by-side on iPad. Link a change to the worker, tool, tests and checkpoint that produced it. |
| **Devices** | Paired hosts, their availability and last sync | Project scopes, permissions, connection route, revocation, notification privacy, diagnostics and cache controls. |

Use a native SwiftUI interface, not a scaled-down terminal. On iPad, keep the session list, conversation and inspector visible together when space permits. Support keyboard navigation, Dynamic Type, VoiceOver reading order, Reduce Motion and sufficient contrast. Use spoken labels and explicit plus/minus symbols in diffs, not color alone. Never put an approval behind a swipe gesture alone.

### A decision is an evidence view

```text
Mac Studio  ›  turboedit  ›  Fix lock contention
Reviewer · waiting 52 s                         LIVE

Run a verification task?
  cargo test -p turboedit-workspace
  Working directory: turboedit/
  Network: off        Writes: build output

Why this is needed                     [Expand]
What changed                           [2 files]
Last test failure                       [View]

[Deny with reason]                  [Allow once]
```

The host supplies the verified action, arguments, working directory, access scope and risk. Render agent-supplied rationale as **untrusted explanation**, never as the action itself. Put long paths, invisible characters, network destinations and changed arguments behind a clear disclosure; if the exact operation cannot be rendered safely, require desktop review. Avoid agent-authored buttons masquerading as native controls. A question has **Reply** and **Skip**, never **Allow**.

### Native features worth building

- **Voice:** push to dictate, preview and edit before sending. Prefer on-device transcription where supported. Explicitly indicate host processing before transmitting audio. Stop recording immediately on interruption. Never turn spoken text into an approval.
- **Live Activities and widgets:** opt-in counts, elapsed time and high-level state only. A tap opens the authenticated app. No source, prompts, budget particulars, command text or actionable approvals on the Lock Screen.
- **Share extension:** attach a screenshot, text or crash report to a selected conversation after preview and size checks. Mark every imported item as untrusted. Strip location metadata by default.
- **Shortcuts:** open a session, show pending decisions or draft a task. Do not expose unrestricted commands or one-tap authorization to Siri, widgets or deep links.
- **Continuity:** opaque host/session/turn references rather than transcript URLs. Resolve them only after authenticating and checking project scope. Keep a local “last reviewed” cursor per device.

## Connectivity: Iroh first, not Iroh only

[Iroh](https://docs.iroh.computer/) is the recommended first transport to prototype. Its authenticated, end-to-end encrypted QUIC connections can use a direct path when feasible and relay when necessary. This fits a laptop behind NAT and a phone moving among Wi-Fi, cellular and VPNs. **No transport reaches every network.** Locked-down proxies, captive portals, blocked relays, an offline host or iOS suspension can still prevent a session.

```mermaid
flowchart LR
    A[iOS UI] --> B[Local projection and command queue]
    B --> C[epiCradle mobile protocol]
    C <-->|Authenticated direct connection| H[Host companion gateway]
    C <-->|Encrypted payload| R[Iroh relay]
    R <-->|Encrypted payload| H
    H --> P[Device scopes and policy]
    P --> K[epiCradle kernel]
    K --> E[Events, CAS and project state]
    H -. Opaque wake hint .-> N[Optional push broker]
    N -. APNs .-> A
```

| Deployment | Preferred path | Failure behavior |
| --- | --- | --- |
| Personal | Paired Iroh endpoints, direct or approved relay | Retry with jitter and show last sync. No public raw TCP listener. |
| Private network | Organization-managed relays or an already authenticated private route | Honor configured endpoints only; never contact public discovery or relays when disabled. |
| Restrictive enterprise | Optional mutually authenticated gateway over an approved network, subject to identical application controls | If unsupported, explain which route failed. Never silently downgrade to plaintext, a generic HTTP tunnel or an unpinned endpoint. |
| Offline / suspended | Last authorized local projection | Label it stale. Refresh on foreground. No background socket guarantee. |

Build a small transport interface for authenticated peer identity, connect, stream, cancellation, reachability and diagnostics. Keep event formats, policy and delivery semantics independent of transport. Isolate high-priority decisions and cancellation from bulk diff transfers with separate streams and bounded queues. Use paging, backpressure and explicit byte limits. Reconnect on path failures rather than assuming migration always succeeds.

**Prototype gate:** pin compatible Rust and iOS bindings, verify the supported iOS architectures, background/foreground teardown, key storage, binary size and relay behavior on real devices. Prefer maintained bindings; if necessary expose a minimal Rust library through an XCFramework and a versioned Swift bridge. Do not reimplement QUIC or invent a cryptographic protocol. Evaluate relay costs, metadata retention, availability, privacy and self-hosting before selecting production infrastructure. Relays can observe routing and timing metadata even when payloads are encrypted. Direct connectivity can reveal peer IP addresses.

## Pairing, identity and authorization

1. **Opt-in host.** Remote access is off by default. A local operator enables a dedicated companion gateway. Do not forward the general daemon socket, expose the dashboard, or ship the desktop bearer token to a phone.
2. **One-time enrollment.** A QR invite contains protocol version, pinned host endpoint identity, permitted rendezvous hints, a random single-use invitation and a short expiry (target: two minutes). Never include provider keys, transcripts, workspace paths or long-lived admin credentials. Do not log the invitation. Enforce expiry, attempt limits and atomic consumption at the host.
3. **Mutual verification.** Bind enrollment to the authenticated transport peer and the phone's device identity. Use a reviewed pairing mechanism with an independently displayed verification phrase. Require local host confirmation. A copied QR must not be sufficient to enroll a device.
4. **Device custody.** Use iOS Keychain with device-only protection for persistent key material. Use Secure Enclave-backed keys only for supported operations, such as a separate user-presence signing key; do not assume the transport's native key can be stored there. Keep provider secrets, Git credentials and host key material on the host.
5. **Least privilege.** Each pairing has a stable device ID, allowed project IDs, capabilities, expiry and revocation generation. Capabilities are a ceiling: intersect them with the operator's rights, Cedar, current trust, taint, plan mode and sandbox limits on every action. A model, repository file or relay cannot grant rights.
6. **Revocation.** The desktop can immediately close all channels for one device, invalidate pending challenges and stop future notifications. Reject replayed commands from revoked generations. A lost offline phone cannot be remotely erased by this protocol; limit caching accordingly. Replacing host identity requires explicit re-pairing.

| Capability | View-only | Collaborator | Approver |
| --- | :---: | :---: | :---: |
| See permitted session summaries and redacted events | Yes | Yes | Yes |
| Read allowed diffs and artifacts | Separate scope | Separate scope | Separate scope |
| Submit prompts or answer questions | No | Yes | Separate scope |
| Stop a running turn | No | Separate scope | Separate scope |
| Decide a specific pending action once | No | No | Yes, with fresh local authentication |
| Change trust, grant persistent permissions, modify policy, disclose secrets or enroll devices | No | No | No |

A prompt can cause actions in an auto-approved host session. Treat prompt submission as a powerful capability, not simple text entry. Start mobile-created sessions in Plan mode. Refuse mobile submission to auto-approved sessions unless a host policy explicitly allows it. Keep network or destructive approvals desktop-only for the initial release.

## Protocol and state ownership

epiCradle already has a shared [kernel](../crates/epicradle-runtime/src/kernel.rs), [daemon IPC](../crates/epicradle-runtime/src/ipc.rs), [typed events](../crates/epicradle-types/src/events.rs) and [dashboard projections](../crates/epicradle-web/src/api.rs). Reuse their semantics, not an unrestricted tunnel to their endpoints. Examples include `session/events` with `after_seq`, `session/meter`, `session/cancel`, `session/approve` and `session/answer`. Verify each transport's disconnect behavior. **A pending response channel is not a durable approval.**

The following is a proposed narrow API, not an existing wire contract:

| Operation | Contract |
| --- | --- |
| `hello` | Negotiate protocol version, features, authorized projects, host epoch and limits. Incompatible clients fail closed. |
| `sync` | Fetch a consistent snapshot of active turns, unresolved decisions, device scopes and per-session watermarks. |
| `events` | Page forward from an authorized cursor, then subscribe. Return a reset signal for missing history. Do not infer gaps from filtered host sequence numbers. |
| `evidence` | Fetch a bounded redacted diff, log range or permitted artifact by scoped reference. A content hash alone is not permission. |
| `submit`, `answer`, `cancel` | Separate typed operations with stable command IDs, project/session IDs and turn preconditions. No raw shell or arbitrary RPC. |
| `decide` | Single-use decision bound to the exact pending request and a fresh host challenge. Returns a durable receipt or a specific rejection. |
| `receipt` | Query by command ID after a lost reply. Distinguish accepted, running, completed, denied, expired, cancelled and unknown. |

### Correctness under disconnects

- The host owns execution. Mobile subscriptions detach without killing an ordinary host-owned turn. Explicit cancellation is a separate request; show **Stop requested** until acknowledged. Preserve stricter lifetimes for operations that require an attached operator.
- Persist the projection and cursor together. On reconnect, reauthorize, reconcile active turns and decisions, then replay deltas. Deduplicate by host epoch, project, session and event identity. Treat streaming tokens as ephemeral; replace provisional content with completed host events.
- Persist a host-side idempotency record before admitting a mutating command. Same ID and payload returns the existing receipt; same ID with different content is a conflict. If execution state is ambiguous after a crash, reconcile rather than replaying side effects. Do not promise exactly-once delivery.
- For approvals, bind the decision to host, device generation, project, repository, session, turn, call, exact action digest, relevant file or task version, policy generation and expiry. Use a reviewed canonical encoding and standard authentication libraries. The host checks all preconditions again and atomically consumes the request. A competing desktop decision wins if first. Stale, changed, cancelled, expired or restarted requests require fresh review.
- If existing desktop approvals are process-local, integrate a shared broker at the host before enabling mobile decisions. Never create a second independent approval queue. On restart invalidate orphaned approvals; do not reconstruct authorization from an old notification or chat message.
- Offline mode permits local drafts only. Always show the current destination and let the user confirm sending after reconnection. No offline approvals, queued cancellations or silent prompt resubmission.

## iOS lifecycle and privacy

Use an actor-isolated connection per active host and a local read model consumed by SwiftUI. Persist only needed summaries and cursors by default, protected with iOS Data Protection. Make content caching opt-in with TTL, size caps, purge-on-unpair and backup exclusion. Blur sensitive app-switcher snapshots. Treat Markdown, URLs, filenames, tool output and attachment metadata as untrusted input. No automatic remote image fetches, HTML execution or link opening.

Push is optional. The personal no-broker mode works whenever the app is foregrounded. For timely alerts, the host sends a minimal, rate-limited wake hint through an opt-in APNs provider. The provider owns APNs credentials, not host enrollment authority. Push contains no workspace or session identifiers meaningful outside the pairing, no content and no approval token. On tap, authenticate, fetch current state and navigate only if still relevant. Treat delivery as best effort: notifications may arrive late, twice or never. Budget background work as an optimization, not a correctness dependency. Request camera, local network, notification and microphone access only when the feature needs it.

## Delivery plan and release gates

1. **Transport spike.** Two physical iPhones and a Mac/Linux host. Pair, send a synthetic event, roam between networks, force relay, suspend and resume, revoke. Demonstrate diagnostics without credentials or content. Compare battery, bandwidth and latency using the same workload.
2. **Read-only vertical slice.** One host, one project, Inbox, session timeline, checklist, meter, redacted changes and reconnect. No push service required. Review all event and attachment exports against a field allowlist.
3. **Collaboration.** Drafts, foreground streaming, questions, receipts, cancellation, multiple repositories and hosts. Add optional generic notifications. Test dropped acknowledgements and simultaneous desktop use.
4. **Approvals.** Ship only after independent security review, shared pending-state integration, revocation tests, stale-decision tests, accessible evidence rendering and durable audit verification. Desktop-only fallback remains available.
5. **Native polish.** Voice, share sheet, iPad layouts, Handoff, Live Activities, Shortcuts, private relays and managed-device controls. Measure actual use before expanding background activity.

### Acceptance tests

| Scenario | Pass condition |
| --- | --- |
| Same LAN, cellular behind NAT, UDP blocked, relay-only, VPN, captive portal, sleeping host | Connect by an allowed route or explain failure; no security downgrade. |
| Wi-Fi → cellular during a 20 MB diff | Decision and stop traffic remain responsive; no duplicate timeline entries or repeated execution. |
| Kill app immediately after sending a prompt or approval | Receipt reconciliation shows the actual outcome. No automatic second execution. |
| Two phones and desktop resolve the same request | One transition wins, the others see the winning state; one action at most. |
| A file, policy, repo, device scope or host epoch changes mid-review | Prior decision is rejected. User sees why and can reload evidence. |
| QR photographed, expired or replayed; device revoked while connected | No unauthorized enrollment, continued event delivery or new commands. |
| Notification delayed or disabled | Foreground sync recovers every pending decision; stale notifications cannot authorize anything. |
| Malicious tool output mimics a button or links to another project | Content stays inert. Native controls and host authorization remain authoritative. |
| Accessibility sizes and VoiceOver | Scope, risk, exact target and decision can be reviewed without clipping or color-only distinctions. |

**Proposed performance targets, not measurements:** cached inbox visible within 500 ms on the oldest supported phone; warm foreground reconnect and first fresh state within 3 s at p95 on a healthy path; interactive state updates within 500 ms at p95 once connected under a defined reference network. Measure direct and relay paths separately. Record only opt-in aggregate timings, route class, bytes, reconnect reason and queue depth. Never record prompts, hostnames, endpoint identities, tokens or file contents in analytics.

## Decisions before implementation

- Which minimum iOS version and device class should define the test fleet? Which managed-device policies are mandatory?
- Can the first pilot use foreground-only sync, or must an APNs service be operated from day one? Who owns its availability and deletion policy?
- Which relay regions, metadata retention and enterprise egress restrictions are acceptable? Is a relay-only privacy option required and supported by the chosen release?
- Which host processes own pending actions today, and which must be refactored before a phone can safely decide them?

**Recommended first milestone:** a read-only phone showing a real host session across a network change, followed by revocation from the desktop. Prove the connection and the boundary before adding remote control.

## References and validation notes

- [epiCradle architecture](ARCHITECTURE.md), [dashboard behavior](WEB_UI.md), [sandbox guarantees](SANDBOX.md) and [recovery model](OPERATIONS.md).
- [Iroh documentation](https://docs.iroh.computer/) — direct connectivity, relay fallback and authenticated, encrypted QUIC. Confirm exact binding support and deployment behavior in the spike.
- Apple implementation references to validate before shipping: [background notifications](https://developer.apple.com/documentation/usernotifications/pushing-background-updates-to-your-app), [Keychain Services](https://developer.apple.com/documentation/security/keychain-services), [Local Authentication](https://developer.apple.com/documentation/localauthentication), [ActivityKit](https://developer.apple.com/documentation/activitykit), [App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/). These are implementation checkpoints, not claims of tested platform behavior or review approval.

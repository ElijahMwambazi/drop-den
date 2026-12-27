# Work queue

`/ship next` runs `scripts/ship-next.sh`, which reads this file. It follows epic #20; if the two disagree, fix this file.

How the script reads it:
- Items are lines starting `- #<number>`.
- An indented `Depends on: #a #b` immediately below an item adds prerequisites that the issue describes in prose. These apply to both numbered and automatic runs.
- **Prerequisites** must all be closed before anything else starts. If one is open, `/ship next` stops and says which.
- **Deferred** sections are never picked by `/ship next`. Ship one deliberately with `/ship <number>`.
- Every other section is the queue, in file order. File order is priority.
- A line `Requires: #a #b` directly under a queue heading is a **phase gate**: nothing in that section is picked until every issue it names is closed. Gates are the architectural prerequisites; they follow the order of the phases in epic #20 and are maintained here by hand, so update them when the epic changes.
- An item is ready when its issue is open, it has no open pull request (on an `ai/issue-<n>-*` branch, or saying `Closes #<n>`) and no `ai/issue-<n>-*` branch on the remote, its section's gate issues are all closed, and every issue in its `Depends on` list is closed. Several dependencies are all required.
- An issue closes when its pull request merges with `Closes #<n>` in the description.

Check the order against the issues' `Depends on` lists with `scripts/ship-next.sh --check`. See the current status with `scripts/ship-next.sh --list`.

## Prerequisites (finished by hand before the queue starts)

- #1 Local host claim and reset consistency
- #5 Keep PIN verification off the host lock

PR #59 closed both issues. Keep them here so reopening either stops the queue.

## Phase 0: stabilise Home and shared code

The epic lists #1 and #5 here; they are Prerequisites above.

- #2 Storage ownership and startup cleanup
- #6 Durable, consistent transfer decisions
- #4 Portable filenames
- #7 ZIP reliability and temporary file cleanup
- #8 Concurrent uploads
- #9 Download response headers
- #17 Free space and reservation accounting
- #52 Web and Android test coverage, extended as Office features land

## Phase 1: Office boundaries and the transfer model

Requires: #2 #6 #4 #7 #8 #9 #17

- #39 Separate installations, storage and credentials
- #40 Staff identity and session contracts
- #21 Profile switch and backend restrictions
  Depends on: #39 #40
- #41 One transfer reference with multiple files
- #42 Lifecycle, visibility and atomic decisions
- #43 Idempotent retries
- #30 Operator documentation and threat model, updated through delivery

## Phase 2: design foundation (independent of identity)

- #38 Accessibility baseline
- #31 Design tokens, brand configuration and shared components

## Phase 2: identity, permissions and administration

Requires: #39 #40

- #44 Microsoft Entra sign-in and MFA policy
- #45 Permission matrix for staff, administrators and auditors
- #46 Staff directory and offboarding
- #28 Administrative separation

## Phase 3: transfer controls and history

Requires: #21 #39 #40 #41 #42

- #25 Purpose, classification and readable references
- #22 One eligible staff recipient
- #27 Audit events and restricted timelines
- #26 Revoke the whole transfer
- #29 Per-transfer expiry in Lusaka time
- #50 Separate file disposal, history and audit retention

## Phase 4: complete staff journeys

Requires: #21 #31 #41 #42

- #23 Inbox, Sent and New transfer shell
- #32 Empty, error and expired states
- #34 Responsive inbox
- #33 Review and accept or decline
- #35 Recipient picker
- #24 Draft and review before upload
- #36 Server-side undo
- #37 Delivery history and revocation

## Phase 5: deployment and recovery (needs IT and Compliance answers)

Requires: #42 #44 #45

The epic lists the open questions (scanner and server OS, proxy and certificate source, allowed-staff group, audit retention, classification levels). `/ship` stops on a question that has no recommended answer, so check the epic before running these.

- #47 HTTPS, WebSockets and approved proxy configuration
- #48 Quarantine and scanning
- #49 Encrypted storage and key recovery
- #51 Restore and reconcile revoked access
- #53 Deployment, monitoring and operations

## Home backlog (independent of Office, lowest priority)

- #3 HTTP Range requests for audio and video preview
- #10 Rate limit and cap messages
- #11 RateLimiter eviction
- #12 Minor cleanups

## Deferred: needs a person or a later release

- #54 Browser pilot with fictional documents and assigned staff (people run the acceptance tests; also needs the organisation's own go-ahead)
- #57 Native Android readiness (a separate release; required before Office is enabled in the Android wrapper)
- #55 Optional notification emails (after the pilot)
  Depends on: #54
- #56 Document requests (after the pilot)
  Depends on: #54

## Deferred: Home features, independent of Office

- #13 Media player modal for shared files
- #14 Shared folders backend
- #15 Shared folders UI
  Depends on: #13 #14
- #16 Download a shared folder as a streaming ZIP
  Depends on: #14
- #18 Resumable uploads
- #19 Spike: live camera, microphone and screen streaming

(#20 is the epic and is never shipped.)

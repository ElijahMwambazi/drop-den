# Work queue

`/ship next` takes the first item below whose issue is open, has no open pull request or `ai/issue-<n>-*` branch, and whose `Depends on #N` issues are all closed. An item is done when its issue is closed, which happens when its pull request merges (`Closes #<n>`).

Reorder freely. Add an item by writing its issue number.

## Before this queue starts (by hand)

- #1 and #5 are on branch `fix/host-claim-loopback`. Finish the proxy follow-up there, open its pull request, merge it. The items below assume that is merged.

## Phase 0: safety and robustness

- #2 Startup storage cleanup safety
- #17 Storage cap accounts for real free disk space
- #4 Non-ASCII filenames and Windows reserved names
- #7 ZIP download-all robustness
- #8 Global upload lock
- #3 HTTP Range requests for audio and video preview
- #6 Accept and reject persist before mutating memory
- #9 `nosniff` on downloads
- #10 Rate limit and cap messages
- #11 RateLimiter eviction
- #12 Minor cleanups

## Office profile, backend first

- #21 Office profile switch
- #22 Required single recipient
- #25 Purpose, classification and readable transfer IDs
- #29 Per-transfer expiry in Lusaka time
- #26 Revoke access
- #27 Audit log
- #28 Administrators cannot open others' transfers

## Office profile, design and screens

- #31 Design foundation
- #38 Accessibility baseline
- #23 Office UI shell
- #32 Empty, error and expired states
- #33 Review an incoming transfer
- #34 Inbox
- #35 Recipient picker
- #24 New transfer flow
- #36 Review and send, with undo window
- #37 Sent details and revoke dialog
- #30 Office documentation and threat model

## Not queued yet

- #13 to #16, #18, #19 (media player, shared folders, resumable uploads, streaming): larger, add when ready.
- #20 is the epic.

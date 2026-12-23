# stack-connect-core

Shared Rust core of [StackConnect](https://github.com/r1b2ns/stack-connect), the open-source iPhone and iPad app for App Store Connect and Firebase. It holds the networking, authentication, providers and account-export crypto, behind one plugin-based contract, and is exposed to Swift and Kotlin with UniFFI and to Dart with flutter_rust_bridge.

[![CI](https://github.com/r1b2ns/stack-connect-core/actions/workflows/ci.yml/badge.svg)](https://github.com/r1b2ns/stack-connect-core/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/r1b2ns/stack-connect-core)](https://github.com/r1b2ns/stack-connect-core/releases/latest)
![Rust 1.96](https://img.shields.io/badge/rust-1.96-orange)
[![MIT license](https://img.shields.io/badge/license-MIT-green)](LICENSE)

Consumed by:

- **iOS**, natively through **UniFFI**: from 1.1.0 on, each [release](https://github.com/r1b2ns/stack-connect-core/releases) ships a prebuilt `StackCoreFFI.xcframework.zip` that the app downloads as a SwiftPM binary target, so building the app needs no Rust toolchain.
- **Kotlin Multiplatform** (Android and desktop JVM), through **UniFFI** too: see [Kotlin](#kotlin).
- **Flutter** (Android and desktop, in [stack-connect-flutter](https://github.com/r1b2ns/stack-connect-flutter)) through **flutter_rust_bridge**, behind the `frb` cargo feature.

See [RUST_CORE_PLAN.md](RUST_CORE_PLAN.md) for the design and roadmap, and [Contributing](#contributing) to get started.

## Status

**Plugin-based multi-service architecture.** The core is a hub: each external service
plugs in as a `Provider` implementing a common contract, registered in a `registry`.
Adding a service touches neither the core nor the FFI facade — see
[RUST_CORE_PLAN.md](RUST_CORE_PLAN.md) (§3 contract, §4 how to add a service).

**App Store Connect — fully migrated.** The `appstore` provider exposes 19 capabilities,
each as an `async` sub-object off `Provider`:

| | |
| --- | --- |
| `Apps` | list apps (`GET /v1/apps`, `links.next` pagination) |
| `Reviews` | customer reviews (paged) + reply/delete + review submissions |
| `AppStoreVersions` | versions read (the date of a scheduled release included) + create/update/delete; App Review details read + create/update; localizations read + `update_localization` (sets) or `change_localization` (sets, or empties with `AttributeChange.Clear`, sent as `null`) |
| `Builds` | enriched read + page/group/detail/current + lifecycle/relationship writes |
| `BetaGroups` | groups + testers read/write, tester count, resend invite |
| `BetaBuildLocalizations` | per-build "What to Test" read/write |
| `BetaAppLocalizations` | app-level feedback email + description read/write |
| `BetaAppReviewDetail` | TestFlight "Test Information" (contact + demo account) |
| `BetaFeedback` | TestFlight tester feedback: screenshot and crash submissions (newest first, with tester + build), crash log text, delete; screenshot URLs are passed through with their expiration date |
| `AppMetadata` | app info / localizations; `change_app_info_localization_privacy` can also empty a privacy URL or text |
| `AccessibilityDeclarations` | accessibility declarations |
| `Users` | team users + invitations |
| `Devices` · `BundleIds` · `Certificates` · `Profiles` | provisioning |
| `Analytics` | analytics report requests (create + list), reports, instances and segments (download, gunzip, TSV parse) |
| `Webhooks` | App Store Connect webhooks (API key only): list an app's webhooks, read, create (`WebhookCreate`), patch (`WebhookUpdate`, only the set fields), delete; test pings; deliveries since a date (`filter[createdDateGreaterThanOrEqualTo]` is mandatory) and resend; `fetch_build_upload` (version, build number, state of a `buildUploads` id); `fetch_server_notification_urls` / `update_server_notification_urls` read and patch the app's App Store Server Notifications URLs (`AppServerNotificationUrls`: production and sandbox URL + `V1`/`V2` version; `AppServerNotificationUrlsUpdate` with a `ServerNotificationFieldChange` per field: `Keep` is not sent, `Set`, `Clear` sent as `null`; 409 attribute / 422 → `InvalidAttribute`, messages never echo the URLs set). `WebhookEventType` covers the 12 documented event types plus `Unknown { raw }` (`webhook_event_type_raw` / `webhook_event_type_from_raw` convert). Failures the host explains are `StackError::Webhook { reason: WebhookErrorReason, status, message }`: 409 `TooManyWebhooks` / `InvalidAttribute`, 401, 403 (role), 404, 429, 5xx (`ServerError`: the write may have been applied, read back first) |
| `AppIcons` | `fetch_icon_url(app_id)`: the latest build's `iconAssetToken` as a URL (the same lookup as `AppMetadata.fetch_icon_url`, which stays for existing callers); `None` without a build |

**Stores category.** `Provider::stores()` returns a `Stores` facet that gives both
stores one shared shape per capability: `apps()`, `releases(app)`, `builds(app)`,
`team(developer_id)`, `tester_groups(app)` and `listings(app, release)` (plus
`releases_and_tester_groups(app)`, one Play edit for both) return
`StoreApp`, `StoreRelease`, `StoreBuild`, `TeamMember`, `TesterGroup` and
`StoreListing`. Each record has an `origin` (account, `apple` | `googlePlay`, the
store's own id), a `schema_version` and a typed `details` enum that keeps the raw
store values. The mappers live in `providers/*/normalize.rs`. `SyncService` persists
the records as the blob types `stores.app`, `stores.release`, `stores.build`,
`stores.team_member`, `stores.tester_group` and `stores.listing`
(`sync_store_*`, including `sync_store_releases_and_tester_groups`), and deletes
this account's blobs of the synced type the store no longer returns (persist and
prune of one type and scope run under one lock, so concurrent syncs cannot delete
each other's fresh saves).
The per-store facets and the legacy `"app"` blob are unchanged.

A generic `SyncService` drives persistence over the host's `BlobStore`. The typed
`StackError::PendingAgreements` surfaces App Store Connect 403 *pending agreements*
across every capability call. The iOS app runs on this core **only** — the legacy
`appstoreconnect-swift-sdk` has been removed.

**App Store Connect with "Sign in with Apple ID".** Next to the API key (`connect`),
an account can run on an Apple ID web session:

| | |
| --- | --- |
| Sign-in | `AppleIdSignIn` (`new()`, or `with_saved_session(blob)` to sign in again): `start(email, password)` runs SRP-6a with Apple's s2k derivation and hashcash (`X-Apple-HC`); the password never goes on the wire and is wiped after use. The `AppleSignInStep` it returns asks for a two-factor code (`NeedsCode`, by trusted device or SMS via `request_sms(phone_id)`), then `submit_code(code, method)`; `teams()` lists the Apple ID's teams and `finish()` returns the opaque, versioned session blob (cookies, widget key, Developer Portal teams). |
| Storage | The host keeps the blob in secure storage behind the `SessionStore` foreign trait (`load` / `save`). The core never stores the password, so it cannot sign in again by itself. |
| Connect | `connect_with_apple_session(account_id, team_id, session_store, debug_logger)`: App Store Connect calls go to the web API (`appstoreconnect.apple.com/iris/v1`) and provisioning to the Developer Portal (`developer.apple.com/services-account`), with per-host CSRF tokens and team switching. Refreshed cookies are saved back through `SessionStore` after every response that sets them. |
| Limits | Analytics Reports and Webhooks are left out of `capabilities()` (their calls are `Unsupported` without a request); renaming or deleting a bundle id is `Unsupported` without a request. An HTTP 401 (or a session refused while switching team) is `StackError::SessionExpired`: the host must ask the user to sign in again. |
| Logging | Session cookies, `scnt`, `X-Apple-*` session headers and CSRF tokens are redacted from both log sinks. |
| Bindings | UniFFI and FRB (`apple_sign_in` / `FrbAppleSignIn`, and an FRB `connect_with_apple_session` that takes the blob as bytes; read the refreshed session back with `FrbProvider::take_refreshed_session`). |

`just test-session-mode` replays the App Store Connect client tests on a web session.
The dev-only `apple_signin_probe` binary (feature `apple-signin-probe`) runs a real
sign-in from a terminal.

**Google Play — apps, reviews, app detail, icons, release and user management in the
core.** The `googleplay` provider (`ServiceKind::GooglePlay`) exposes `Apps`, `Reviews`,
`AppDetails`, `StoreListings`, `Tracks`, `AppIcons`, `ReleaseManagement` and `PlayUsers`;
every App Store Connect-only accessor returns `None`. The writes are review replies,
`Tracks.apply_release_change` (the one call that commits an edit) and the `PlayUsers`
calls.

| | |
| --- | --- |
| Credentials | `clientEmail` / `privateKeyId` / `privateKey`, which the host extracts from the service account's JSON key file. The key is parsed eagerly at `connect` (PKCS#8 or PKCS#1, raw or JSON-escaped, RSA ≥ 2048-bit), so a bad key fails there with `InvalidCredentials`. |
| Auth | `auth::oauth_jwt`: an RS256 JWT-bearer assertion (RFC 7523) exchanged at `https://oauth2.googleapis.com/token` for the `androidpublisher` + `playdeveloperreporting` scopes; the access token is cached with a 60 s refresh margin and dropped on a 401 (the call is then retried once). |
| Auth with "Sign in with Google" | `connect_with_access_token(.googlePlay, account_id, token_provider, debug_logger)` instead of `connect`: the host implements the `AccessTokenProvider` foreign trait (`async access_token(account_id) -> String`), which the core asks before **every** request (`auth::host_token`). The core never caches, stores or refreshes the token and never sees a refresh token; the token must carry the same two scopes. A provider failure is `Auth` (a host `Auth` keeps its message verbatim, a host `Network` passes through, a stalled host times out after 30 s as `Network`); a Google 401 is `Auth` **without** a retry, and access errors name "the signed-in Google account" instead of a service account. Quota / rate limits keep the `Http 429` shape. The token is never logged: the opt-in `DebugLogger` trace redacts its `Authorization` header. Same capabilities as a service-account provider. App Store Connect answers `Unsupported`. |
| `Apps` | `GET https://playdeveloperreporting.googleapis.com/v1beta1/apps:search` with `pageToken` pagination (the Android Publisher API has no list-apps endpoint). `AppInfo.id` = `bundleId` = the package name; `platform` = `"ANDROID"`. |
| `validate()` | Token exchange, then `apps:search?pageSize=1`. `Ok` means the key works and the Reporting API is enabled, not that any app is visible yet, nor that the Android Publisher API is enabled. |
| `Reviews` | The shared `Reviews` handle, on `androidpublisher/v3/applications/{package}/reviews`. `fetch_customer_reviews` follows `tokenPagination.nextPageToken` (`maxResults=100`, at most 100 pages). `fetch_customer_reviews_page`: Play has no server-side sort or filter, so `sort` must be `""` or `-createdDate` (Google's own order, most recent first; anything else is `Unsupported`), `filter_rating` is applied to each fetched page (a page can come back short or empty while `next_token` is still set), and `limit` is clamped to 1–100. `reply_to_review` posts `reviews/{id}:reply`; the text is sent as is and Google's own error comes back if it is too long. `delete_review_response` and the three review-submission methods are `Unsupported` (Play has no equivalent). |
| `AppDetails` | `fetch_app_details(app_id)` → `AppDetailsInfo` (default language, contact email/phone/website) from `edits.details`. Doubles as the "can this service account reach package X?" check: `Ok` = yes, `Http 404` = no such package, `Auth` = no access or API disabled. |
| `StoreListings` | `fetch_store_listings(app_id)` → `[StoreListingInfo]` (language, title, short/full description, video) from `edits.listings`. |
| `Tracks` | `fetch_tracks(app_id)` → `[TrackInfo]` (track name + releases: name, status, version codes as decimal strings, user fraction, release notes, in-app update priority, optional country targeting) from `edits.tracks`; tracks without a release are included. `fetch_release_summaries(app_id, track)` → `[ReleaseSummaryInfo]` (track, name, raw `releaseLifecycleState`, version codes) from `GET applications/{package}/tracks/{track}/releases`, **without an edit** (a `404` track is an empty list). `fetch_bundles(app_id)` → `[BundleInfo]` (version code, SHA-256) from `edits.bundles`. |
| `ReleaseManagement` | `Tracks.apply_release_change(app_id, track, change, options)` → the committed `TrackInfo`. See *Release changes* below. |
| `PlayUsers` | `Provider.play_users()`, on `androidpublisher/v3/developers/{developer_id}/users` (no edit). `fetch_users` (`pageSize=-1`, the only value Google accepts, so one request returns every user; a `nextPageToken` is still followed, at most 100 pages) → `[PlayUserInfo]` (email, resource name, raw `accessState`, `expirationTime`, account permissions, grants, `partial`); `invite_user` (`users.create`, then one `grants.create` per grant, since `User.grants` is output-only; a failed grant removes the new invitation again, best effort); `update_user` (`users.patch?updateMask=developerAccountPermissions,expirationTime`, so `None` clears the expiry); `delete_user`; `set_grant` (`grants.patch?updateMask=appLevelPermissions`, falling back to `grants.create` on a `404`); `delete_grant`. Permissions are raw strings both ways. The developer ID (the number in a Play Console URL) is checked locally (digits only, else `Http 404`), as are e-mails and grant package names (`Http 400`); these messages start with `local validation failed:` and end with `request not sent to Google`. An unknown developer account is `Http 404` naming the ID; a denied call is `Auth` naming "Admin (all permissions)" and keeping Google's message. |
| `AppIcons` | `fetch_icon_url(app_id)` → the app icon at 512 px, read from the **public** store page `GET https://play.google.com/store/apps/details?id={package}&hl=en` with no credentials (no token is minted, no `androidpublisher` call, no edit). See *App icons* below. |

*Reviews, as mapped onto `CustomerReview`:* `id` is an **opaque composite**,
`{packageName}/{reviewId}` (the reply endpoint needs the package, and the store-agnostic
`reply_to_review` only receives the review id). Hosts must pass it back unchanged and
never parse it; an id the core did not produce is rejected with `Decode` before any
request. `rating` = `starRating`; Play's `text` (`title<TAB>body` when the review has a
title) is split into `title`/`body`; `reviewer_nickname` = `authorName`; `created_date` is
the latest user comment's `lastModified` (Play has no creation date) as
`YYYY-MM-DDTHH:MM:SSZ`; `territory` is `None`; the developer reply becomes `response`
(same id as the review, `state` = `None`). App version, device and reviewer language are
not mapped yet.

*Google's review API limits* ([reply-to-reviews](https://developers.google.com/android-publisher/reply-to-reviews)):
it only returns reviews users **created or modified within the last week** (older ones
are only in the Play Console CSV export), only reviews **with a comment**, and only for
**production** versions of the app. Quotas: 200 `GET`s per hour, 2000 replies per day.
Replies of more than about 350 characters are rejected, and HTML is stripped.

*App icons (`AppIcons`):* the Android Publisher API only exposes an app's images through
`edits.images.list`, which needs an edit, and opening an edit invalidates any other edit
of the same service account and app (see *Edit sessions* below). Icons are wanted for
every app in a list, so they never go through edits: the core reads the public store
page instead and takes its `og:image` meta tag (attribute order, quoting and HTML
entities such as `&amp;` are tolerated). Only an `https://` URL on a
`*.googleusercontent.com` host (Play uses `play-lh.googleusercontent.com`) is accepted;
the image-server options after the last `=` (e.g. `=s0-br30`) are replaced with `=s512`,
the size the App Store icon defaults to. Results: a published app → `Some(url)`; `404`
(unpublished, unknown, or not visible in the store) → `None`; a `200` page without a
usable `og:image` (e.g. a consent page, or a foreign image host) → `None` plus a debug
log line; an invalid package name → `None` without a request; any other non-2xx →
`Http`; transport failure → `Network`. At most 8 MiB of the page is read (a page is about
1.3 MB, with the tag past the first megabyte), and the page body is never written to the
debug log, only its size. Store visibility, not Play Console access, decides the result,
so an app the service account cannot see may still have an icon, and an app that is not
live in the store (never published, or only on internal/closed testing tracks) has none.

*Release changes (`ReleaseManagement`):* one `ReleaseChange` (`SetRollout`, `Halt`,
`Resume`, `Complete`, `UpdateMetadata`, `CreateRelease`, `Promote`) is one committed edit:
insert → `edits.tracks.get` (fresh; for `Promote` also the source track) → apply →
`edits.tracks.update` (a full replace of the track's `releases[]`) → `edits.validate` →
`edits.commit`. On any failure after the insert the edit is deleted (best effort) and the
original error is returned, so nothing is published half-way. The releases are edited as
the raw JSON Google returned, so fields the core does not model survive the full replace.
A release is targeted by its version codes, compared as a set of integers (never by name
or position); one that is not on the track any more is `ReleaseNotFound` and nothing is
written. Values Google documents as invalid (a rollout fraction outside `(0, 1)`, an
in-app update priority outside `0..=5`, a version code that is not a positive integer)
are a local `Http 400` before any edit is opened; which status transitions are allowed is
left to `edits.validate`, whose refusal comes back as `Http` with Google's message.
`CommitOptions.send_for_review == false` sends `changesNotSentForReview=true`;
`changes_in_review_behavior` maps to `changesInReviewBehavior` (omitted when `None`).
A new release replaces what it supersedes: a draft replaces the draft; an `inProgress`
release replaces the draft and any running or halted rollout and keeps the completed
release; a `completed` release replaces every release on the track, and `Complete`
drops the release it supersedes. Writes share the edit lock with the edit-based reads.

*Edit sessions (`AppDetails`, `StoreListings`, `Tracks`):* the Android Publisher API only
serves these inside an edit, so each call inserts an edit, reads, and **always** deletes
the edit, even when the read fails. A failed delete is traced and otherwise ignored,
and never replaces the read's result. **Side effect:** Google keeps one open edit per
service account and app, and inserting one invalidates the previous one. A read here
therefore breaks an edit that the same service account has open elsewhere, e.g. a CI
upload in progress. Use a separate (read-only) service account for this app if CI
publishes with one. Within one connected provider, edit sessions are serialized so that
concurrent reads cannot invalidate each other.

*Google-side setup:*
1. In the service account's Google Cloud project, enable the **Google Play Developer
   Reporting API** (apps) **and** the **Google Play Android Developer API** (reviews,
   details, listings, tracks).
2. Invite the service-account email in Play Console › Users and permissions:
   - "View app information (read-only)" for `Apps`, reading `Reviews`, and
     `AppDetails` / `StoreListings` / `Tracks` (reads);
   - "Reply to reviews" for `reply_to_review`;
   - "Release to production, exclude devices, and use app signing by Google Play"
     (production tracks) or "Release to testing tracks" (every other track) for
     `apply_release_change`;
   - "Admin (all permissions)" for `PlayUsers` (expected; not confirmed by Google's docs).

   `AppIcons` needs neither an API nor a permission: it reads the public store page.

   Google does not document which permission `edits.insert` checks for a read-only use.
   If the edit-based reads are denied with view-only access, the error is an `Auth`
   that names the app and the service account. Access can take hours to propagate.

*Errors* map onto the existing `StackError` variants, plus `ReleaseNotFound` (appended
last) for a release change whose target left the track. A disabled API
(`SERVICE_DISABLED`, named with its activation URL) or missing access (403, or the 401
`permissionDenied` the Android Publisher API sends) is `Auth` with an actionable
message that names the app and the permission. A package Google does not know is
`Http 404` ("Google Play found no app with package name …"). A package name that breaks
Android's naming rules gets the same `Http 404`, decided locally without a request.
A quota or rate limit is `Http 429`, whatever Google answered (a 429, or a 403 whose
status/reason or message says so, e.g. "Listing releases quota exceeded."): the message
says it is not a permission problem and names `Retry-After` when Google sends it.
Server errors are `Http`. Every error mapped from a Google response keeps
Google's message verbatim and ends with the HTTP status and the resource called, e.g.
`(HTTP 404 on GET developers/5374/users)`; every local rejection reads
`local validation failed: …; request not sent to Google` and describes the rejected
value's shape (see [docs/LOGGING.md](docs/LOGGING.md)). The iOS app connects Google Play accounts and lists
apps through the core; the Flutter apps only label the service so far. The Play-only
capabilities (`AppDetails`, `StoreListings`, `Tracks`, `AppIcons`, `ReleaseManagement`,
`PlayUsers`) and `connect_with_access_token` have no FRB wrappers yet (Play reviews
already work through `FrbReviews`; `Capability` itself crosses FRB).

**Design as built.** Each provider owns a concrete authenticator (`auth::es256` for App
Store Connect, `auth::oauth_jwt` for Google) and shares `http_debug` for sending and
tracing requests; there is no common `Authenticator` trait. App Store Connect picks
between the API key and the Apple ID web session through `AppStoreAuth`
(`providers/appstore/auth.rs`); Google Play between the service account and the
host token through `GoogleAuth`,
which Firebase and Pub/Sub share. Every provider is always compiled in: the cargo
features are `frb` (Dart binding), `cli` (embedded `uniffi-bindgen`) and
`apple-signin-probe` (the dev-only sign-in CLI).

**Firebase and Pub/Sub.** Two objects of their own, next to `Provider`: a new
`ServiceKind`, `Capability` or `StackError` case would break the exhaustive switches of
the iOS and Flutter apps, so none was added. The iOS app keeps its own Firebase clients.

| | |
| --- | --- |
| Connect | `connect_firebase` (service account: `clientEmail`, `privateKey`, optional `privateKeyId` and `tokenUri`) or `connect_firebase_with_access_token` (a host token, asked before every request) → `FirebaseProvider`. `connect_google_pubsub` (service account only) → `GooglePubSub`. |
| `projects()` | projects (every page), one project, its linked Google Analytics property |
| `apps()` | iOS, Android and web apps (every page; one kind failing keeps the others), create, rename, remove, config file |
| `remote_config()` | read, validate and publish a template, add or replace a condition, version history, snapshots. Fields the core does not know are kept (`extra_json`). `publish` needs the template's ETag; `*` is refused. Pure functions compare two snapshots, lay out a template and format JSON. |
| `analytics()` | dashboard, summary and active users from the Google Analytics Data API, realtime included |
| `messaging()` | send a message (FCM v1), Android delivery data |
| `app_distribution()` | releases of an app |
| `GooglePubSub` | the topic, Google Play's publisher role on it, and the push subscription of Play revenue alerts |
| Errors | `GoogleApiError`: `Core` wraps a `StackError`; `Refused` says why Google said no (`ScopeInsufficient` with the scope, `ApiDisabled` with the activation link, `PermissionDenied`, `Conflict`, `RateLimited`, …) |

There is no FRB wrapper for them.

**Code hosts.** `connect_code_host(host, account_id, store, debug_logger, audit_sink)` →
`CodeHostProvider`, with its own error type (`CodeHostError`) for the same reason. The
store holds a personal access token and where it is for (`https` only):

- **GitHub** (github.com and Enterprise Server): `token`, `baseUrl` (`https://host/api/v3`);
- **GitLab** (gitlab.com and self-managed): `token`, `instanceUrl` (`https://host`, tidied up by
  `code_instance_address`, which also says why an address is refused);
- **Azure DevOps** (dev.azure.com): `token`, `organization` (its name or address, read by
  `code_organization_name`). `current_user()` gives the organization as the host spells it.

| | |
| --- | --- |
| `supports(capability)` | what this host has beyond what every one does; a call for the rest is `CodeHostError::Unsupported` |
| `repositories()` | the account's, by path, extras, stars, watching, search, contributors, forks, write access |
| `history()` | branches, tags, commits, a commit and its diffs, pushes, tag creation |
| `contents()` | directories, files (text, binary, too large), README |
| `pipelines()` | runs, jobs (the ones not created yet included), the end of a failing log, re-run, cancel, start a workflow |
| `deployments()` | GitHub: the environments a run waits for, approve and reject. GitLab: a deployment's missing approvals, approve (then start its job) and reject, the deployment that blocks a job, start a manual job. Azure DevOps: answer an approval a pipeline waits for |
| `pull_requests()` | lists, detail, files, reviewers, conversation, checks, reviews (Azure DevOps' five votes too), comments, merge (rule bypass included) |
| `issues()` | lists, detail with sub-issues, comments, create, edit, labels. Azure DevOps: work items |
| `releases()` | lists, by tag or id, create, generated notes |
| `feed()` | activity feed, repository activity, inbox and its writes (on Azure DevOps, what waits for the user) |
| `settings()` | repository settings, one change at a time, branch rules (protected branches on GitLab, policies on Azure DevOps) |
| `webhooks()` | list, create, update, delete, and keeping one webhook of the push relay in place. Azure DevOps: also one for a whole project |
| Functions | `code_*`: the address of a GitLab server, the name of an Azure DevOps organization, diffs, run overview and progress, workflow inputs, task lists, tag names, version suggestions, release notes, webhook events per alert |

The token goes to the account's own origin and nowhere else: redirects are followed by hand,
a next page on another server ends the listing, and a CI log is downloaded from its signed URL
without it. There is no FRB wrapper.

## Logging

The host installs one process-wide, **redacted** log sink at startup:
`set_core_logger(logger, min_level)` with a `CoreLogger` foreign trait
(`log(level, target, message)`; iOS: `setCoreLogger(logger:minLevel:)`). Levels are
`Error` (5xx, transport failures), `Warn` (4xx, local validation failures, failed
writes and cleanups), `Info` (writes and their outcome, token retries) and `Debug`
(one line per HTTP request, reads, paging). Targets name the area (`http`, `auth`,
`googleplay`, `googleplay.users`, `googleplay.edits`, `googleplay.tracks`,
`googleplay.reviews`, `googleplay.icons`, `appstore`, `firebase`, `pubsub`, `codehost`), so the host can map them to
logging categories.

Every request logs its method, host and path (never the query), status and duration;
a non-2xx adds the request id and a summary of the error body (Google's `code`,
`status`, `message`, `details[]` reasons and types). A code host's line names only the host,
the method and the status: its URLs name private repositories. Access tokens, `Authorization`
headers, private keys, JSON key contents and JWTs never reach the sink, and e-mails
are masked (`d***@agency.example`). This is separate from `connect`'s opt-in
`DebugLogger`, which prints unredacted cURLs for debugging. Full reference, examples
and the redaction rules: [docs/LOGGING.md](docs/LOGGING.md).

## Network audit

For an on-device audit of everything the app sends and receives, the host can pass a
`NetworkAuditSink` foreign trait (`record(entry)`, `capture_bodies()`) as the optional
trailing `audit_sink` argument of `connect`, `connect_with_access_token`,
`connect_with_apple_session` and the `AppleIdSignIn` constructors (Swift:
`auditSink:`, default `nil`). The core then hands it one structured, **raw**
`NetworkAuditEntry` per HTTP exchange (each retry attempt and each transport failure
included): method, full URL, ordered request and response headers (`Set-Cookie`
included), bodies (decompressed text; binary, oversized or disabled bodies are omitted
with a state and their size), status, timing, HTTP version, the `operation` that caused
the call (`reviews.fetch_customer_reviews`, `google.oauth.token`, …), the `provider`,
the `account_id`, and a credential hint with a JWT's `exp`. The host encrypts entries
and masks secrets itself; the core logs none of it. Firebase and Pub/Sub entries arrive
with their credentials already masked, and so do those of the code hosts. Without a sink nothing is captured.
The Flutter binding does not expose it. Entry fields, body states, credential hints and
the full list of operation names: [docs/NETWORK_AUDIT.md](docs/NETWORK_AUDIT.md).

## Encrypted files

`.scexport` (one account) and `.scbackup` (full backup) share one container, byte-compatible
with the iOS app (`export_container.rs` documents it). UniFFI exports:

- `decrypt_scexport(file, password)` / `encrypt_scexport(account, password)`: a `.scexport` as
  a `ScexportFile` record. It keeps every field of the file and its own credential keys
  (`issuerID`, `serviceAccountJSON`, …), which are not the `credential_schema` keys.
- `open_export_container(file, password)` / `seal_export_container(plaintext, password)`: the
  container alone, as raw bytes, for the `.scbackup` JSON the host owns. An empty password is
  how a backup "without a password" is written.

Failures are `ExportFileError`. Each call derives a key (about 600,000 PBKDF2 rounds): run it
off the main thread. The Flutter binding keeps its own `decrypt_scexport` / `encrypt_scexport`,
which carry fewer fields and use the schema keys.

## Kotlin

One generated Kotlin source, two natives packages, published as a Kotlin Multiplatform
library with an Android and a JVM target:

| Coordinates | Contents | JNA it brings |
| --- | --- | --- |
| `io.github.r1b2ns.stackconnect:stack-core:1.11.0` | the entry point: Gradle picks one of the two below per target | |
| `…:stack-core-android:1.11.0` (AAR) | wrapper + `libstack_core.so` for `arm64-v8a`, `armeabi-v7a`, `x86_64` (16 KB pages), R8 rules; `minSdk` 26 | `jna@aar` |
| `…:stack-core-jvm:1.11.0` (jar) | wrapper + the desktop natives built so far (`darwin-aarch64`, `linux-x86-64`, `win32-x86-64`) | `jna` jar |

`just publish-kotlin` builds everything and publishes it to **`build/maven`** (gitignored).
The version is `stackCoreVersion` in `bindings/kotlin/gradle.properties`; publishing the same
version again replaces it, and Gradle does not cache a `file:` repository, so the app sees the
new build at once.

In the consuming KMP module, declare it **once, in `commonMain`**. The API is visible from
common code, and JNA comes along for each target:

```kotlin
// settings.gradle.kts
dependencyResolutionManagement {
    repositories {
        google()
        mavenCentral()
        maven("../stack-connect-core/build/maven")
    }
}

// build.gradle.kts of the module (Android + JVM targets only)
kotlin {
    sourceSets {
        commonMain.dependencies { api("io.github.r1b2ns.stackconnect:stack-core:1.11.0") }
    }
}

// build.gradle.kts of the Android application. JNA's AAR also has x86 and MIPS natives, for
// which the core has none: without this the app installs there and crashes.
android { defaultConfig { ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") } } }
```

How the API reads in Kotlin (package `io.github.r1b2ns.stackcore`):

- Functions and methods are `camelCase`; `async` ones are `suspend` functions and run on the
  core's own threads. Enums are `UPPER_SNAKE_CASE` entries (`ServiceKind.GOOGLE_PLAY`); an enum
  with data is a sealed class (`WebhookEventType.Unknown(raw)`).
- `StackError` is **`StackException`** and `ExportFileError` is `ExportFileException`, both
  sealed. The error's `message` field is **`detail`** in Kotlin, because `Throwable.message`
  already exists; `message` is a debug rendering (`status=404, detail=…`).
- `u16`, `u32` and `u64` are `UShort`, `UInt` and `ULong` (`error.status.toInt()`, `limit = 50u`).
- Records are `data class`es with `val`s. They print every field, secrets included: do not log
  the ones that hold credentials. A `ByteArray` field compares by reference.
- Objects (`Provider`, `Reviews`, …) hold a native handle and are `AutoCloseable`: close them
  or use `use { }`. Closing twice is safe; a call after `close()` throws
  `IllegalStateException`. A handle that is never closed is freed when it is garbage collected.
- Foreign traits are interfaces the app implements (`CredentialStore`, `BlobStore`,
  `SessionStore`, `AccessTokenProvider`, `CoreLogger`, …). They are called on the core's
  threads. An `AccessTokenProvider` throws `StackException`; any other exception becomes
  `StackException.Auth`.
- Synchronous functions block: call `connect` for Google Play and everything in
  [Encrypted files](#encrypted-files) from a background dispatcher.

Natives and smoke test: `just kotlin-smoke` loads the library on this machine's JVM.
`build/build-jvm-uniffi.sh <macos|linux|windows>` adds one desktop native; each platform
builds on itself, so a jar for all of them gathers the folders of
`bindings/kotlin/src/jvmMain/resources` from three machines before publishing. Building needs
JDK 17+, the Android SDK with `ndk;28.2.13676358`, and `cargo-ndk`.

## Layout

```
crates/stack_core/                    # the core crate
  src/
    auth/es256.rs                     # ES256 (P-256 / .p8) JWT for App Store Connect
    auth/oauth_jwt.rs                 # Google service-account RS256 JWT-bearer -> access token
    auth/google_auth.rs               # service account | host token, for every Google provider
    auth/host_token.rs                # host-supplied bearer token (user OAuth sign-in), asked per request
    auth/apple_session/               # Apple ID web sign-in: SRP, hashcash, 2FA flow, cookie jar,
                                      #   session blob, Developer Portal teams
    auth/token.rs                     # token cache primitives shared by the authenticators
    apple_id.rs                       # AppleIdSignIn: the exported sign-in object
    export_container.rs               # encrypted container of .scexport / .scbackup files (AES-GCM, v1/v2/v3)
    export_file.rs                    # UniFFI surface: decrypt/encrypt_scexport, open/seal_export_container
    crypto.rs                         # .scexport payload of the Flutter binding (feature = "frb")
    http_debug.rs                     # shared HTTP send + debug tracing (runnable cURL; capped, body-less variant for HTML pages)
    audit/                            # network audit (NetworkAuditSink): task-local scope, entry recorder, credential hints
    logging/                          # host log sink (CoreLogger): levels, targets, redaction, HTTP line formats
    domain.rs                         # uniffi::Record value types (AppInfo, ...)
    domain/stores.rs                  # shared Stores records (StoreApp, StoreRelease, ...) + blob type names
    error.rs                          # StackError (uniffi::Error)
    ports.rs                          # foreign traits: CredentialStore, BlobStore, DebugLogger, CoreLogger,
                                      #   AccessTokenProvider, SessionStore, NetworkAuditSink
    facade.rs                         # available_services / credential_schema / connect / connect_with_access_token /
                                      #   connect_with_apple_session / make_sync_service / set_core_logger
    service/
      provider.rs                     # Provider + Capability (the uniform contract)
      kind.rs                         # ServiceKind / CredentialField
      registry.rs                     # ServiceKind -> concrete plugin
      sync.rs                         # SyncService over BlobStore
      stores_sync.rs                  # Stores blob writes + per-account stale pruning
      capabilities/                   # one module per capability (sub-object off Provider)
    providers/appstore/               # the App Store Connect plugin: client, provider, auth (API key | web session),
                                      #   normalize + stores (Stores category)
    providers/googleplay/             # the Google Play plugin: client (transport + Reporting API), play_auth
                                      #   (service account | host token), reviews, edits (edit-session reads),
                                      #   releases, release_change + track_writes (release management), users,
                                      #   store_page (icons from the public store page), error, timestamp, provider,
                                      #   normalize + stores (Stores category)
    providers/codehost/               # code hosts: areas/ (traits + exported handles), github/ (the adapter),
                                      #   model/, logic/ (no requests), http (token, redirects, paging, polling)
    providers/google/                 # shared by Firebase and Pub/Sub: client, scopes, GoogleApiError
    providers/firebase/               # projects, apps, remote_config/, analytics, messaging, app_distribution
    providers/pubsub.rs               # Pub/Sub topic + push subscription of Play revenue alerts
    frb_api.rs / frb_generated.rs     # flutter_rust_bridge facade (feature = "frb")
    bin/uniffi-bindgen.rs             # embedded bindgen, pinned to the runtime version
    bin/apple_signin_probe.rs         # dev-only Apple ID sign-in CLI (feature = "apple-signin-probe")
bindings/
  swift/                              # SwiftPM package consumable by the iOS app (binaryTarget)
    StackCoreRust.xcframework         # generated: iOS device + simulator
    Sources/ · Tests/ · smoke/        # generated bindings · XCTest (sim) · host smoke
  kotlin/                             # Kotlin Multiplatform library (Android AAR + JVM jar)
    src/generated/ · src/*/           # generated wrapper and natives (gitignored) · src/jvmTest: host smoke
  dart/stack_core_rust/               # Dart package consumable by the Flutter apps (path dep)
    lib/stack_core_rust.dart          # barrel re-exporting the generated FRB surface
    flutter_rust_bridge.yaml          # FRB codegen config
    lib/src/rust/                     # generated FRB bindings (gitignored)
build/
  build-xcframework.sh               # generates StackCoreRust.xcframework + Swift bindings
  gen-swift.sh                       # generates the Swift bindings (UniFFI library mode)
  gen-kotlin.sh                      # generates the Kotlin bindings (UniFFI library mode)
  build-android-uniffi.sh            # builds libstack_core.so (UniFFI) for the Android AAR
  build-jvm-uniffi.sh                # builds the desktop library (UniFFI) for the JVM jar
  publish-kotlin.sh                  # all of the above, published to build/maven
  kotlin-smoke.sh                    # builds + runs the Kotlin cross-FFI smoke on the host JVM
  gen-dart.sh                        # generates the Dart FRB bindings into bindings/dart
  build-android.sh                   # builds libstack_core.so (FRB) into the Flutter jniLibs
  build-desktop.sh                   # builds the FRB desktop library (windows | linux | macos) into target/<triple>/release
  swift-smoke.sh                     # builds + runs the cross-FFI smoke on the host
```

All generated binding artifacts (the Swift wrapper/xcframework, the Kotlin wrapper and its
natives, and the Dart `lib/src/rust/`) are **gitignored** — regenerated locally from the core crate.

## Development

Rust toolchain **1.96.0** (pinned in `rust-toolchain.toml`). Recipes via [`just`](https://github.com/casey/just):

```bash
just                       # list recipes
just test                  # cargo test -p stack_core (1793 lib + 26 facade tests)
just test-session-mode     # App Store Connect client tests on an Apple ID web session
just build-xcframework     # Swift bindings + xcframework (macOS)
just publish-kotlin        # Kotlin bindings (AAR + JVM jar) into build/maven
just kotlin-smoke          # Kotlin cross-FFI smoke on the host JVM
just gen-dart              # Dart FRB bindings into bindings/dart (regenerates frb_generated.rs)
just build-android         # libstack_core.so (FRB) into the Flutter jniLibs
just build-desktop macos   # FRB desktop library (default: windows) into target/<triple>/release
just clean                 # remove target/ + generated bindings + xcframework

cargo fmt --all
cargo clippy --all-targets --all-features -- -D warnings
```

The `frb` feature is **off by default**, so the iOS staticlib and the default
`cargo test` are unaffected by the Flutter binding. UniFFI is pure proc-macro
(`uniffi::setup_scaffolding!()`); `uniffi-bindgen` is embedded as a crate bin, pinned to
the same version as the runtime.


## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first, follow the [Code of Conduct](CODE_OF_CONDUCT.md), and report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

Released under the MIT License. See [LICENSE](LICENSE).

stack-connect-core is an independent project and is not affiliated with, endorsed by or sponsored by Apple Inc. or Google LLC.

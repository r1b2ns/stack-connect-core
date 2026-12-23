import Foundation

// Cross-FFI host smoke test: drive the generated Swift binding into the Rust core.
// Run via ./build/swift-smoke.sh (links the macOS staticlib).
//
// Everything here is OFFLINE: it exercises the synchronous metadata surface
// (availableServices / credentialSchema), the synchronous `connect`, which reads
// secrets through the Swift CredentialStore callback, and async capability calls
// that the core rejects before sending anything — no network is touched.

func fail(_ msg: String) -> Never {
    FileHandle.standardError.write(Data("FAIL: \(msg)\n".utf8))
    exit(1)
}

// 1) Service registry crosses the FFI: App Store Connect and Google Play are available.
let services = availableServices()
guard services.contains(.appStoreConnect) else {
    fail("availableServices() did not contain .appStoreConnect: \(services)")
}
print("ok: availableServices() contains .appStoreConnect")
guard services.contains(.googlePlay) else {
    fail("availableServices() did not contain .googlePlay: \(services)")
}
print("ok: availableServices() contains .googlePlay")

// 2) Credential schema crosses the FFI with the expected per-service fields.
let schema = credentialSchema(kind: .appStoreConnect)
let keys = schema.map { $0.key }
guard keys == ["issuerId", "keyId", "privateKeyP8"] else {
    fail("credentialSchema keys mismatch, got: \(keys)")
}
print("ok: credentialSchema(.appStoreConnect) keys are \(keys)")

let playKeys = credentialSchema(kind: .googlePlay).map { $0.key }
guard playKeys == ["clientEmail", "privateKeyId", "privateKey"] else {
    fail("credentialSchema(.googlePlay) keys mismatch, got: \(playKeys)")
}
print("ok: credentialSchema(.googlePlay) keys are \(playKeys)")

// 3) Foreign-trait callback: while connecting, Rust calls back into the Swift
//    CredentialStore. With no secrets stored, `connect` must throw
//    .InvalidCredentials, and the store must have been asked FIRST for the
//    `issuerId` of "acct-1" — proving the Rust→Swift callback crossed the FFI.
final class RecordingStore: CredentialStore, @unchecked Sendable {
    var asked: [(accountId: String, key: String)] = []
    func secret(accountId: String, key: String) -> String? {
        asked.append((accountId: accountId, key: key))
        return nil // force the "missing credentials" path
    }
    func setSecret(accountId: String, key: String, value: String) {}
    func delete(accountId: String) {}
}

let store = RecordingStore()
do {
    _ = try connect(kind: .appStoreConnect, accountId: "acct-1", store: store, debugLogger: nil)
    fail("expected connect to throw on missing secret")
} catch let error as StackError {
    guard case .InvalidCredentials = error else {
        fail("expected .InvalidCredentials, got \(error)")
    }
    guard let first = store.asked.first else {
        fail("Rust never called back into the Swift store")
    }
    guard first.accountId == "acct-1", first.key == "issuerId" else {
        fail("Rust did not consult the store first for (acct-1, issuerId), got: \(store.asked)")
    }
    print("ok: Rust invoked the Swift CredentialStore callback first with \(first)")
} catch {
    fail("unexpected error type: \(error)")
}

// 4) Google Play connects offline (the RSA test key is parsed and test-signed
//    locally) and advertises its capabilities, each reachable as a handle.
final class PlayStore: CredentialStore, @unchecked Sendable {
    let secrets: [String: String]
    init(secrets: [String: String]) { self.secrets = secrets }
    func secret(accountId: String, key: String) -> String? { secrets[key] }
    func setSecret(accountId: String, key: String, value: String) {}
    func delete(accountId: String) {}
}

// swift-smoke.sh runs from the repo root.
let pemPath = "crates/stack_core/tests/fixtures/test_rsa_private_pkcs8.pem"
guard let pem = try? String(contentsOfFile: pemPath, encoding: .utf8) else {
    fail("could not read the test key at \(pemPath)")
}
let playStore = PlayStore(secrets: [
    "clientEmail": "play-bot@my-project.iam.gserviceaccount.com",
    "privateKeyId": "0123456789abcdef0123456789abcdef01234567",
    "privateKey": pem,
])

let play: Provider
do {
    play = try connect(kind: .googlePlay, accountId: "play-bot", store: playStore, debugLogger: nil)
} catch {
    fail("connect(.googlePlay) failed: \(error)")
}
let playCapabilities = play.capabilities()
guard playCapabilities == [.apps, .reviews, .appDetails, .storeListings, .tracks, .appIcons, .releaseManagement, .playUsers] else {
    fail("Google Play capabilities mismatch, got: \(playCapabilities)")
}
print("ok: Google Play capabilities are \(playCapabilities)")

guard let playReviews = play.reviews(), let appDetails = play.appDetails(),
      let appIcons = play.appIcons(),
      play.storeListings() != nil, play.tracks() != nil, play.playUsers() != nil else {
    fail("a Google Play capability handle is missing")
}
guard play.appStoreVersions() == nil, play.builds() == nil else {
    fail("Google Play exposed an App Store Connect-only handle")
}
print("ok: Google Play exposes reviews/appDetails/storeListings/tracks/appIcons handles")

// 5) The new async surface crosses the FFI and its typed errors come back,
//    still offline: each call is rejected locally before any request.
do {
    _ = try await appDetails.fetchAppDetails(appId: "not a package")
    fail("expected fetchAppDetails to reject an invalid package name")
} catch let error as StackError {
    guard case .Http(let status, _) = error, status == 404 else {
        fail("expected .Http(404) for an invalid package name, got \(error)")
    }
    print("ok: fetchAppDetails(invalid package) -> .Http(404) without a request")
} catch {
    fail("unexpected error type: \(error)")
}

do {
    // A name no Play app can have has no store page: nil, decided locally.
    guard try await appIcons.fetchIconUrl(appId: "not a package") == nil else {
        fail("expected fetchIconUrl to answer nil for an invalid package name")
    }
    print("ok: fetchIconUrl(invalid package) -> nil without a request")
} catch {
    fail("fetchIconUrl threw for an invalid package name: \(error)")
}

do {
    _ = try await playReviews.replyToReview(reviewId: "not-a-play-review-id", body: "hi")
    fail("expected replyToReview to reject a foreign review id")
} catch let error as StackError {
    guard case .Decode = error else {
        fail("expected .Decode for a foreign review id, got \(error)")
    }
    print("ok: replyToReview(foreign id) -> .Decode without a request")
} catch {
    fail("unexpected error type: \(error)")
}

do {
    _ = try await playReviews.fetchCustomerReviewsPage(
        appId: "com.example.app", sort: "rating", filterRating: [], limit: 10, pageToken: nil)
    fail("expected fetchCustomerReviewsPage to reject a server-side sort")
} catch let error as StackError {
    guard case .Unsupported = error else {
        fail("expected .Unsupported for sort=rating, got \(error)")
    }
    print("ok: fetchCustomerReviewsPage(sort: rating) -> .Unsupported without a request")
} catch {
    fail("unexpected error type: \(error)")
}

// Network audit: a Swift NetworkAuditSink crosses the FFI as the optional
// trailing `auditSink:` (callers without it compile unchanged, as above). A
// call the core rejects before sending reaches no sink: entries are per
// exchange, and nothing went on the wire.
final class RecordingAuditSink: NetworkAuditSink, @unchecked Sendable {
    var entries: [NetworkAuditEntry] = []
    func record(entry: NetworkAuditEntry) { entries.append(entry) }
    func captureBodies() -> Bool { true }
}
let auditSink = RecordingAuditSink()
do {
    let audited = try connect(
        kind: .googlePlay, accountId: "play-bot", store: playStore, debugLogger: nil,
        auditSink: auditSink)
    guard let auditedDetails = audited.appDetails() else {
        fail("the audited provider has no appDetails handle")
    }
    _ = try? await auditedDetails.fetchAppDetails(appId: "not a package")
    _ = try AppleIdSignIn(auditSink: auditSink)
} catch {
    fail("audited connect failed: \(error)")
}
guard auditSink.entries.isEmpty else {
    fail("a request-less call produced audit entries: \(auditSink.entries)")
}
print("ok: connect(auditSink:) and AppleIdSignIn(auditSink:) accept a Swift NetworkAuditSink")

// Encrypted files: the raw container and its typed error cross the FFI.
do {
    let sealed = try sealExportContainer(plaintext: Data("{}".utf8), password: "")
    guard try openExportContainer(file: sealed, password: "") == Data("{}".utf8) else {
        fail("the export container did not round-trip")
    }
    _ = try openExportContainer(file: sealed, password: "wrong")
    fail("expected a wrong password to be rejected")
} catch ExportFileError.InvalidPassword {
    print("ok: the export container round-trips and a wrong password -> .InvalidPassword")
} catch {
    fail("unexpected error: \(error)")
}

// A version made without its scheduled date still compiles, as existing callers do.
let scheduledVersion = AppStoreVersionInfo(
    id: "ver-1", appId: "app-1", platform: "IOS", appStoreState: nil, appVersionState: nil,
    versionString: "2.0.0", copyright: nil, releaseType: "SCHEDULED", createdDate: nil)
guard scheduledVersion.earliestReleaseDate == nil else {
    fail("a version without a scheduled date has one")
}
print("ok: AppStoreVersionInfo.earliestReleaseDate is optional to pass")

// An update names only what it changes.
let textsUpdate = AppStoreLocalizationUpdate(keywords: .set(value: "notes,sync"), supportUrl: .clear)
let privacyUpdate = AppInfoLocalizationPrivacyUpdate(privacyPolicyUrl: .clear)
guard textsUpdate.supportUrl == .clear, textsUpdate.marketingUrl == nil,
    privacyUpdate.privacyChoicesUrl == nil
else {
    fail("an update changes more than it was told to")
}
print("ok: a URL is cleared with AttributeChange.clear, the rest is left out")

// Firebase is additive for Swift: it connects, and its own typed error crosses.
do {
    let firebase = try connectFirebase(
        accountId: "firebase-bot", store: playStore, debugLogger: nil)
    let template = try remoteConfigSnapshot(
        version: RemoteConfigVersionInfo(
            number: "1", updateTime: nil, author: nil, origin: nil, isForced: false,
            isRollback: false, rollbackSource: nil, note: nil, isLegacy: false, isFirst: true),
        json: "{}"
    ).template
    _ = try await firebase.remoteConfig().publish(
        projectId: "aurora-notes-demo", template: template, etag: nil)
    fail("expected a publish without an ETag to be refused")
} catch GoogleApiError.MissingEtag {
    print("ok: a Remote Config publish without an ETag -> GoogleApiError.MissingEtag")
} catch {
    fail("unexpected error: \(error)")
}

// So are the code hosts, with a typed error of their own.
final class CodeHostStore: CredentialStore, @unchecked Sendable {
    func secret(accountId: String, key: String) -> String? {
        ["token": "ghp_smoke", "organization": "Northwind"][key]
    }
    func setSecret(accountId: String, key: String, value: String) {}
    func delete(accountId: String) {}
}
do {
    let host = try connectCodeHost(
        host: .gitHub, accountId: "gh-1", store: CodeHostStore(), debugLogger: nil)
    guard host.supports(capability: .mergeBypass), !host.supports(capability: .pipelineApprovals) else {
        fail("GitHub does not say what it can do")
    }
    _ = try await host.repositories().find(fullPath: "octocat/..")
    fail("expected a path with .. to be refused")
} catch CodeHostError.InvalidArgument {
    print("ok: a repository path with .. -> CodeHostError.InvalidArgument without a request")
} catch {
    fail("unexpected error: \(error)")
}
do {
    guard codeInstanceAddress(input: "") == .valid(url: "https://gitlab.com"),
        codeInstanceAddress(input: "http://git.example.com") == .insecure
    else {
        fail("a GitLab address is not tidied up")
    }
    let host = try connectCodeHost(
        host: .gitLab, accountId: "gl-1", store: CodeHostStore(), debugLogger: nil)
    guard host.supports(capability: .deploymentApprovals), !host.supports(capability: .mergeBypass) else {
        fail("GitLab does not say what it can do")
    }
    _ = try await host.repositories().find(fullPath: "app")
    fail("expected a path without a namespace to be refused")
} catch CodeHostError.NotFound {
    print("ok: a GitLab project without a namespace -> CodeHostError.NotFound without a request")
} catch {
    fail("unexpected error: \(error)")
}
do {
    guard codeOrganizationName(input: "https://dev.azure.com/Northwind/") == "northwind",
        codeOrganizationName(input: "https://example.com") == nil
    else {
        fail("an Azure DevOps organization is not read")
    }
    let host = try connectCodeHost(
        host: .azureDevOps, accountId: "az-1", store: CodeHostStore(), debugLogger: nil)
    guard host.supports(capability: .pipelineApprovals), !host.supports(capability: .releases) else {
        fail("Azure DevOps does not say what it can do")
    }
    _ = try await host.repositories().starred()
    fail("expected stars to be unsupported on Azure DevOps")
} catch CodeHostError.Unsupported(let capability) where capability == .starring {
    print("ok: the stars of an Azure DevOps account -> CodeHostError.Unsupported without a request")
} catch {
    fail("unexpected error: \(error)")
}

print("SMOKE PASSED")

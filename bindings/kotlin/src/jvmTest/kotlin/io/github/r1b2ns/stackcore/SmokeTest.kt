package io.github.r1b2ns.stackcore

import java.io.File
import java.util.concurrent.CopyOnWriteArrayList
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking

/**
 * Cross-FFI smoke of the generated Kotlin on the host JVM, the counterpart of
 * bindings/swift/smoke/main.swift. Everything is offline: the core rejects each
 * call before it sends anything. All data is fictional.
 */
class SmokeTest {

    private val fixtures = File("../../crates/stack_core/tests/fixtures")

    private class MapCredentialStore(private val secrets: Map<String, String>) : CredentialStore {
        val asked = CopyOnWriteArrayList<Pair<String, String>>()

        override fun secret(accountId: String, key: String): String? {
            asked += accountId to key
            return secrets[key]
        }

        override fun setSecret(accountId: String, key: String, value: String) = Unit

        override fun delete(accountId: String) = Unit
    }

    private fun connectGooglePlay(): Provider {
        val store = MapCredentialStore(
            mapOf(
                "clientEmail" to "play-bot@my-project.iam.gserviceaccount.com",
                "privateKeyId" to "0123456789abcdef0123456789abcdef01234567",
                "privateKey" to fixtures.resolve("test_rsa_private_pkcs8.pem").readText(),
            ),
        )
        return connect(ServiceKind.GOOGLE_PLAY, "play-bot", store, debugLogger = null)
    }

    private fun hexFixture(name: String): ByteArray =
        fixtures.resolve("scexport/$name").readText().trim().chunked(2)
            .map { it.toInt(16).toByte() }.toByteArray()

    // Sync calls

    @Test
    fun `sync functions return lists, records and enums`() {
        assertEquals(listOf(ServiceKind.APP_STORE_CONNECT, ServiceKind.GOOGLE_PLAY), availableServices())
        assertEquals(
            listOf("issuerId", "keyId", "privateKeyP8"),
            credentialSchema(ServiceKind.APP_STORE_CONNECT).map { it.key },
        )
    }

    @Test
    fun `an enum with data is a sealed class`() {
        val unknown = webhookEventTypeFromRaw("SOMETHING_NEW")
        assertEquals("SOMETHING_NEW", assertNotNull(unknown as? WebhookEventType.Unknown).raw)
        assertEquals("SOMETHING_NEW", webhookEventTypeRaw(unknown))
    }

    // Callbacks and errors

    @Test
    fun `connect asks the Kotlin CredentialStore and throws a typed error`() {
        val store = MapCredentialStore(emptyMap())
        val error = assertFailsWith<StackException.InvalidCredentials> {
            connect(ServiceKind.APP_STORE_CONNECT, "acct-1", store, debugLogger = null)
        }
        assertEquals("acct-1" to "issuerId", store.asked.first())
        assertTrue(error.detail.isNotBlank())
        assertEquals("detail=${error.detail}", error.message)
    }

    @Test
    fun `a CoreLogger receives the core's log lines`() {
        val lines = CopyOnWriteArrayList<Triple<LogLevel, String, String>>()
        setCoreLogger(
            object : CoreLogger {
                override fun log(level: LogLevel, target: String, message: String) {
                    lines += Triple(level, target, message)
                }
            },
            LogLevel.DEBUG,
        )
        try {
            connectGooglePlay().use { play ->
                play.appDetails()!!.use { details ->
                    runBlocking { runCatching { details.fetchAppDetails("not a package") } }
                }
            }
        } finally {
            setCoreLogger(null, LogLevel.ERROR)
        }
        assertTrue(lines.isNotEmpty(), "no log line crossed the FFI")
    }

    /** The core awaits a Kotlin `suspend` callback, which fails before any request. */
    @Test
    fun `a suspend AccessTokenProvider is awaited and its error comes back`() = runBlocking {
        val asked = CopyOnWriteArrayList<String>()
        val tokens = object : AccessTokenProvider {
            override suspend fun accessToken(accountId: String): String {
                delay(10)
                asked += accountId
                throw StackException.Network("offline")
            }
        }
        connectWithAccessToken(ServiceKind.GOOGLE_PLAY, "acct-2", tokens, debugLogger = null).use { play ->
            val error = assertFailsWith<StackException.Network> { play.validate() }
            assertEquals("offline", error.detail)
        }
        assertEquals("acct-2", asked.first())
    }

    @Test
    fun `an exception that is not a StackException becomes Auth`() = runBlocking {
        val tokens = object : AccessTokenProvider {
            override suspend fun accessToken(accountId: String): String = error("host bug")
        }
        connectWithAccessToken(ServiceKind.GOOGLE_PLAY, "acct-3", tokens, debugLogger = null).use { play ->
            assertFailsWith<StackException.Auth> { play.validate() }
        }
        Unit
    }

    // Async calls and handles

    @Test
    fun `async calls return values, unsigned numbers and typed errors`() = runBlocking {
        connectGooglePlay().use { play ->
            assertTrue(Capability.REVIEWS in play.capabilities())
            assertNull(play.builds(), "Google Play has no App Store Connect builds")

            val error = play.appDetails()!!.use { details ->
                assertFailsWith<StackException.Http> { details.fetchAppDetails("not a package") }
            }
            assertEquals(404, error.status.toInt())

            play.appIcons()!!.use { icons -> assertNull(icons.fetchIconUrl("not a package")) }

            play.reviews()!!.use { reviews ->
                assertFailsWith<StackException.Unsupported> {
                    reviews.fetchCustomerReviewsPage("com.example.app", "rating", emptyList(), 10u, null)
                }
            }
        }
        Unit
    }

    @Test
    fun `one handle serves concurrent calls`() = runBlocking {
        connectGooglePlay().use { play ->
            play.appIcons()!!.use { icons ->
                val urls = List(50) { async { icons.fetchIconUrl("not a package") } }.awaitAll()
                assertEquals(List<String?>(50) { null }, urls)
            }
        }
    }

    @Test
    fun `a closed handle refuses calls and its parent keeps working`() {
        connectGooglePlay().use { play ->
            val reviews = play.reviews()!!
            reviews.close()
            reviews.close()
            assertFailsWith<IllegalStateException> {
                runBlocking { reviews.fetchCustomerReviews("com.example.app") }
            }
            assertNotNull(play.reviews()).close()
        }
    }

    // Encrypted files

    @Test
    fun `opens a scexport file written by the iOS app`() {
        val file = hexFixture("ios_scexport_v3.hex")
        val account = decryptScexport(file, "senha-fictícia-ção-日本")

        assertEquals("Equipe Fictícia", account.name)
        assertEquals("apple", account.providerType)
        assertEquals("2027-12-31T23:59:59Z", account.expirationDate)
        assertEquals(listOf("view", "edit"), account.rules?.get("apps"))
        assertEquals("FAKEKEY001", account.credentials["privateKeyID"])

        assertFailsWith<ExportFileException.InvalidPassword> { decryptScexport(file, "wrong") }
    }

    @Test
    fun `writes a scexport file that opens again`() {
        val account = ScexportFile(
            id = null,
            name = "Estúdio de Exemplo",
            providerType = "googlePlay",
            createdAt = "2026-01-02T03:04:05Z",
            role = null,
            expirationDate = null,
            rules = null,
            appsBundles = listOf("com.example.alpha"),
            googlePlayDeveloperId = "1234567890",
            credentials = mapOf("serviceAccountJSON" to "{}"),
        )
        assertEquals(account, decryptScexport(encryptScexport(account, "pässwörd"), "pässwörd"))

        val error = assertFailsWith<ExportFileException.InvalidField> {
            encryptScexport(account.copy(name = ""), "pw")
        }
        assertEquals("name", error.field)
    }

    @Test
    fun `opens and seals the raw container of a backup`() {
        val json = """{"kind":"stackconnect.backup"}""".encodeToByteArray()

        assertContentEquals(json, openExportContainer(hexFixture("ios_scbackup_v3_empty_password.hex"), ""))
        assertContentEquals(json, openExportContainer(sealExportContainer(json, ""), ""))
        assertFailsWith<ExportFileException.InvalidFormat> { openExportContainer(json, "") }

        val newer = sealExportContainer(json, "").also { it[4] = 200.toByte() }
        val error = assertFailsWith<ExportFileException.UnsupportedVersion> { openExportContainer(newer, "") }
        assertEquals(200u.toUByte(), error.version)
    }

    // App Store Connect

    @Test
    fun `a version made without its scheduled date still compiles`() {
        val version = AppStoreVersionInfo(
            id = "ver-1", appId = "app-1", platform = "IOS", appStoreState = null, appVersionState = null,
            versionString = "2.0.0", copyright = null, releaseType = "SCHEDULED", createdDate = null,
        )
        assertNull(version.earliestReleaseDate)
        val date = "2026-03-10T09:00:00-07:00"
        assertEquals(date, version.copy(earliestReleaseDate = date).earliestReleaseDate)
    }

    @Test
    fun `an update names only what it changes`() {
        val texts = AppStoreLocalizationUpdate(
            keywords = AttributeChange.Set("notes,sync"),
            supportUrl = AttributeChange.Clear,
        )
        assertEquals(AttributeChange.Clear, texts.supportUrl)
        assertNull(texts.marketingUrl)
        val privacy = AppInfoLocalizationPrivacyUpdate(privacyPolicyUrl = AttributeChange.Clear)
        assertNull(privacy.privacyChoicesUrl)
    }

    // Firebase and Pub/Sub

    private fun firebaseStore() = MapCredentialStore(
        mapOf(
            "clientEmail" to "firebase-bot@aurora-notes-demo.iam.gserviceaccount.com",
            "privateKey" to fixtures.resolve("test_rsa_private_pkcs8.pem").readText(),
        ),
    )

    private fun endedSignIn() = object : AccessTokenProvider {
        override suspend fun accessToken(accountId: String): String =
            throw StackException.Auth("invalid_grant")
    }

    private fun version(number: String) = RemoteConfigVersionInfo(
        number = number, updateTime = null, author = null, origin = null, isForced = false,
        isRollback = false, rollbackSource = null, note = null, isLegacy = false, isFirst = false,
    )

    @Test
    fun `Firebase and PubSub connect with a service account key`() {
        connectFirebase("fb-1", firebaseStore(), debugLogger = null).use { firebase ->
            firebase.projects().close()
            firebase.apps().close()
            firebase.remoteConfig().close()
            firebase.analytics().close()
            firebase.messaging().close()
            firebase.appDistribution().close()
        }
        connectGooglePubsub("gp-1", firebaseStore(), debugLogger = null).close()
        assertFailsWith<StackException.InvalidCredentials> {
            connectFirebase("fb-1", MapCredentialStore(emptyMap()), debugLogger = null)
        }
    }

    @Test
    fun `a Firebase error carries the core error it comes from`() = runBlocking {
        connectFirebaseWithAccessToken("fb-2", endedSignIn(), debugLogger = null).use { firebase ->
            val error = assertFailsWith<GoogleApiException.Core> { firebase.validate() }
            assertEquals("invalid_grant", assertNotNull(error.error as? StackException.Auth).detail)

            val apps = firebase.apps().use { it.fetchApps("aurora-notes-demo") }
            assertEquals(FirebaseAppKind.entries, apps.failures.map { it.kind })
            assertTrue(apps.failures.all { it.error is GoogleApiException.Core })

            val invalid = assertFailsWith<GoogleApiException.InvalidArgument> {
                firebase.appDistribution().use { it.fetchReleases("not-an-app-id") }
            }
            assertTrue(invalid.detail.isNotBlank())
        }
    }

    @Test
    fun `Remote Config is read, edited, compared and never published without an ETag`() = runBlocking {
        val old = remoteConfigSnapshot(
            version("9"),
            """{"conditions": [{"name": "Beta", "expression": "percent <= 10"}],
                "parameters": {"banner": {"valueType": "BOOLEAN", "defaultValue": {"value": "true"},
                                          "conditionalValues": {"Beta": {"useInAppDefault": true}}, "future": 1.10}}}""",
        )
        val banner = old.template.parameters.single()
        assertEquals(RemoteConfigValueType.Boolean, banner.valueType)
        assertEquals(RemoteConfigValueContent.InAppDefault, banner.conditionalValues.getValue("Beta").content)
        assertEquals("""{"future":1.10}""", banner.extraJson)

        val edited = old.template.copy(
            parameters = listOf(
                banner.copy(defaultValue = RemoteConfigValueInfo(RemoteConfigValueContent.Text("false"))),
            ),
        )
        val diff = remoteConfigDiff(old, old.copy(version = version("10"), template = edited))
        assertEquals(1u, diff.changeCount)
        val change = assertNotNull(diff.parameters.single().fields.single() as? RemoteConfigParameterField.Value).change
        assertEquals(RemoteConfigValueContent.Text("true"), change.old)
        assertEquals(RemoteConfigTextChange.Short, change.text)
        assertTrue(isRemoteConfigVersionOlder(version("9"), version("10")))
        assertEquals(1u, remoteConfigContents(edited).parameterCount)
        assertEquals("{\n  \"a\": 1.10\n}", formatJson("""{"a":1.10}"""))

        connectFirebaseWithAccessToken("fb-3", endedSignIn(), debugLogger = null).use { firebase ->
            assertFailsWith<GoogleApiException.MissingEtag> {
                firebase.remoteConfig().use { it.publish("aurora-notes-demo", edited, etag = null) }
            }
        }
        Unit
    }

    // Code hosts

    private fun codeHostStore() = MapCredentialStore(mapOf("token" to "ghp_smoke"))

    private fun codeRepository(path: String) = CodeHostRepository(
        host = CodeHostKind.GIT_HUB, externalId = "1", fullPath = path, name = path.substringAfterLast('/'),
        defaultBranch = "main", webUrl = null, visibility = CodeRepositoryVisibility.PUBLIC,
        lastActivityAtMs = null, summary = null,
    )

    @Test
    fun `a GitHub account connects and says what it can do`() {
        connectCodeHost(CodeHostKind.GIT_HUB, "gh-1", codeHostStore(), debugLogger = null).use { host ->
            assertEquals(CodeHostKind.GIT_HUB, host.host())
            assertTrue(host.supports(CodeHostCapability.MERGE_BYPASS))
            assertEquals(codeHostCapabilities(CodeHostKind.GIT_HUB), host.capabilities())
            host.repositories().close()
            host.history().close()
            host.contents().close()
            host.pipelines().close()
            host.deployments().close()
            host.pullRequests().close()
            host.issues().close()
            host.releases().close()
            host.feed().close()
            host.settings().close()
            host.webhooks().close()
        }
        assertFailsWith<StackException.InvalidCredentials> {
            connectCodeHost(CodeHostKind.GIT_HUB, "gh-1", MapCredentialStore(emptyMap()), debugLogger = null)
        }
    }

    @Test
    fun `a GitLab account connects to the address people type`() = runBlocking {
        val typed = "git.example.com/gitlab/"
        assertEquals(CodeInstanceAddress.Valid("https://git.example.com/gitlab"), codeInstanceAddress(typed))
        assertEquals(CodeInstanceAddress.Insecure, codeInstanceAddress("http://git.example.com"))
        fun store(address: String) = MapCredentialStore(mapOf("token" to "glpat-smoke", "instanceUrl" to address))
        assertFailsWith<StackException.InvalidCredentials> {
            connectCodeHost(CodeHostKind.GIT_LAB, "gl-1", store("http://git.example.com"), debugLogger = null)
        }
        connectCodeHost(CodeHostKind.GIT_LAB, "gl-1", store(typed), debugLogger = null).use { host ->
            assertTrue(host.supports(CodeHostCapability.DEPLOYMENT_APPROVALS))
            val repository = codeRepository("northwind/mobile/app").copy(host = CodeHostKind.GIT_LAB)
            // Refused before anything is sent.
            assertFailsWith<CodeHostException.InvalidArgument> {
                host.deployments().use {
                    it.decide(repository, CodeDeploymentApprovalRequest(CodeDeploymentDecision.APPROVED))
                }
            }
            assertFailsWith<CodeHostException.Unsupported> {
                host.releases().use { it.byId(repository, "1") }
            }
        }
        Unit
    }

    @Test
    fun `a GitLab setting shows before it is saved`() {
        val gitLab = GitLabSettings(
            features = listOf(GitLabFeatureAccess(GitLabFeature.WIKI, GitLabAccessLevel.ENABLED)),
            mergeMethod = GitLabMergeMethod.MERGE, squashOption = GitLabSquashOption.DEFAULT_OFF,
            protectedBranches = null, approvalRules = null, approvalsNeedPaidPlan = true,
        )
        val settings = CodeRepositorySettings(
            name = "App", description = "", homepage = null, topics = emptyList(), defaultBranch = "main",
            visibility = CodeRepositoryVisibility.PRIVATE, isArchived = false, roleName = "Maintainer",
            access = CodeSettingsAccess.CAN_EDIT, deniedPermissions = emptyList(), canArchive = false,
            flags = emptyList(), hostSettings = CodeHostSettings.GitLab(gitLab),
        )
        val change = CodeSettingChange.GitLabAccess(GitLabFeature.WIKI, GitLabAccessLevel.PRIVATE)
        val shown = codeSettingsApplying(settings, change).hostSettings as CodeHostSettings.GitLab
        assertEquals(GitLabAccessLevel.PRIVATE, shown.settings.features.single().level)
    }

    @Test
    fun `an Azure DevOps account connects to an organization`() = runBlocking {
        val typed = "https://dev.azure.com/Northwind/"
        assertEquals("northwind", codeOrganizationName(typed))
        assertNull(codeOrganizationName("https://example.com"))
        assertFailsWith<StackException.InvalidCredentials> {
            connectCodeHost(CodeHostKind.AZURE_DEV_OPS, "az-1", codeHostStore(), debugLogger = null)
        }
        val store = MapCredentialStore(mapOf("token" to "azure-smoke", "organization" to typed))
        connectCodeHost(CodeHostKind.AZURE_DEV_OPS, "az-1", store, debugLogger = null).use { host ->
            assertTrue(host.supports(CodeHostCapability.PIPELINE_APPROVALS))
            assertTrue(host.supports(CodeHostCapability.PROJECT_WEBHOOKS))
            val repository = codeRepository("northwind/Mobile App/app").copy(host = CodeHostKind.AZURE_DEV_OPS)
            // Refused before anything is sent.
            assertFailsWith<CodeHostException.Unsupported> {
                host.releases().use { it.list(repository, null) }
            }
            assertFailsWith<CodeHostException.InvalidArgument> {
                val config = CodeWebhookConfig("https://push.example.com/ci/azure/r1", "whsec-smoke", listOf("x"))
                host.webhooks().use { it.create(repository, config) }
            }
            assertFailsWith<CodeHostException.InvalidArgument> {
                val policies = AzureBranchPolicies("main", requireMinimumReviewers = true, minimumReviewers = 11u)
                host.settings().use { it.saveBranchRules(repository, CodeBranchRules.AzureDevOps(policies)) }
            }
        }
        val events = codeWebhookEvents(CodeHostKind.AZURE_DEV_OPS, listOf(CodeWebhookAlert.RELEASE))
        assertEquals(listOf("git.push"), codeWebhookRepositoryEvents(CodeHostKind.AZURE_DEV_OPS, events))
        assertEquals(6, codeWebhookProjectEvents(CodeHostKind.AZURE_DEV_OPS, events).size)
        assertEquals(emptyList<String>(), CodeProjectWebhookCleanup().keeping)
    }

    @Test
    fun `a code host error keeps its type`() = runBlocking {
        connectCodeHost(CodeHostKind.GIT_HUB, "gh-1", codeHostStore(), debugLogger = null).use { host ->
            // Refused before anything is sent.
            val error = assertFailsWith<CodeHostException.InvalidArgument> {
                host.history().use {
                    it.createTag(codeRepository("octocat/hello"), CodeTagDraft("v1..0", "abc", message = null))
                }
            }
            assertTrue(error.detail.isNotBlank())
        }
        Unit
    }

    @Test
    fun `code host logic needs no connection`() {
        val diff = codeUnifiedDiff("@@ -1,2 +1,2 @@\n a\n-b\n+c")
        assertEquals(1u to 1u, diff.additions to diff.deletions)
        assertEquals(CodeTagNameIssue.INVALID, codeTagNameIssue("v1..0", emptyList()))
        assertEquals("- [x] One", codeTaskListToggling("- [ ] One", 0u))
        val events = codeWebhookEvents(CodeHostKind.GIT_HUB, listOf(CodeWebhookAlert.STAR))
        assertEquals(listOf("workflow_run", "workflow_job", "star"), events)
        val input = assertNotNull(
            codeWorkflowInputs("on:\n  workflow_dispatch:\n    inputs:\n      dry:\n        type: boolean\n"),
        ).single()
        assertEquals(CodeWorkflowInputKind.BOOLEAN, input.kind)
    }
}

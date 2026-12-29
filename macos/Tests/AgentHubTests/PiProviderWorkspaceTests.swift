@testable import AgentHubCore
import Foundation
import XCTest

private enum PiFixture {
    static let sessionId = "0198f3a2-6c1e-7b40-9d55-2f6a8c1e4b70"
    static let cwd = "/Users/example/repo"
    static let path = "/Users/example/.pi/agent/sessions/--Users-example-repo--/2026-11-30T01-00-00-000Z_\(sessionId).jsonl"
    static let extensionPath = "/Users/example/.pi/agent/extensions/agenthub-status.ts"
    static let localConnection = #"{"target":"local","revision":0,"sshHost":null,"configured":false,"machines":[]}"#
    static let remoteConnection = #"{"target":"remote","revision":3,"sshHost":"dev-box","configured":true,"activeMachineId":"m1","activeMachineName":"Dev Box","machines":[{"id":"m1","name":"Dev Box","sshHost":"dev-box","useSudo":false}]}"#
    static let notificationKeys = [
        "notify_pi", "notify_pi_completion", "notify_pi_failure", "notify_pi_reply_needed", "notify_pi_authorization",
    ]

    static func summary(title: String) -> String {
        """
        {"id":"\(sessionId)","sessionKey":"\(sessionId)","title":"\(title)","cwd":"\(cwd)","workspaceRoot":"\(cwd)","path":"\(path)","archived":false,"updatedAt":"2026-11-30T01:00:00Z","messageCount":2,"status":"idle","canRename":true,"canArchive":false,"canDelete":true}
        """
    }

    static func detail(title: String) -> String {
        """
        {"summary":\(summary(title: title)),"events":[{"id":"p-u1","kind":"user_message","text":"检查受管扩展的安装状态"},{"id":"p-a1","kind":"assistant_message","text":"扩展已安装，状态登记可读。"}],"timeline":[{"id":"p-u1","title":"检查受管扩展的安装状态"}],"totalEvents":2,"hasMore":false}
        """
    }

    static func extensionStatus(installed: Bool) -> String {
        #"{"installed":\#(installed),"managedCount":\#(installed ? 1 : 0),"changed":true,"configPath":"\#(extensionPath)"}"#
    }

    static func jsonObject(_ raw: String) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any])
    }

    static func request(_ raw: String) throws -> [String: Any] {
        try XCTUnwrap(jsonObject(raw)["request"] as? [String: Any])
    }
}

final class PiProviderWorkspaceTests: XCTestCase {
    // MARK: - 1. List, detail, rename and delete go to the pi.* namespace; no archive request is ever sent

    @MainActor
    func testPiListDetailRenameAndDeleteUsePiCommandsWithoutArchive() async throws {
        final class SessionState: @unchecked Sendable {
            let lock = NSLock()
            var title = "Pi 会话"
            var deleted = false
        }
        let state = SessionState()
        let renamedTitle = "重命名后的 Pi 会话"
        let transport = MockRuntimeTransport { cmd, _ in
            switch cmd {
            case "remote.get":
                return Data(PiFixture.localConnection.utf8)
            case "system.capabilities":
                return protocol2CapabilitiesFixture(remote: false)
            case "pi.list":
                let (title, deleted) = state.lock.withLock { (state.title, state.deleted) }
                return Data((deleted ? "[]" : "[\(PiFixture.summary(title: title))]").utf8)
            case "pi.detail":
                let title = state.lock.withLock { state.title }
                return Data(PiFixture.detail(title: title).utf8)
            case "pi.rename":
                state.lock.withLock { state.title = renamedTitle }
                return Data(PiFixture.summary(title: renamedTitle).utf8)
            case "sessions.bulkPreview":
                return Data("""
                {"provider":"pi","operation":"delete","items":[{"sessionKey":"\(PiFixture.sessionId)","id":"\(PiFixture.sessionId)","title":"\(renamedTitle)","paths":["\(PiFixture.path)"],"fileCount":1,"bytes":2048,"allowed":true}]}
                """.utf8)
            case "sessions.bulkExecute":
                state.lock.withLock { state.deleted = true }
                return Data("""
                {"provider":"pi","operation":"delete","items":[{"sessionKey":"\(PiFixture.sessionId)","id":"\(PiFixture.sessionId)","status":"succeeded","bytes":2048}]}
                """.utf8)
            default:
                return Data("{}".utf8)
            }
        }
        let suite = "com.lich13.agenthub.pi.workspace.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = RuntimeConnectionStore(transport: transport, defaults: defaults)
        await store.bootstrap()
        XCTAssertEqual(store.target, .local)
        XCTAssertTrue(store.capabilities.piSessions)

        let ws = ProviderWorkspaceStore(store: store, workspace: .pi)
        XCTAssertEqual(ws.provider, .pi)
        XCTAssertFalse(ws.supportsArchive)
        XCTAssertFalse(ws.isRemoteProviderUnsupported)
        XCTAssertFalse(ws.subagentsSupportedForCurrentProvider)
        XCTAssertEqual(ws.batchOperations(for: .active), [.delete])
        XCTAssertEqual(ws.batchOperations(for: .archived), [.delete])

        // List: one pi.list request without an `archived` argument, even when the archive drawer flag is forced on
        ws.archivedOpen = true
        await ws.fetchSessionList()
        XCTAssertNil(ws.errorMessage)
        XCTAssertEqual(ws.activeItems.map(\.sessionKey), [PiFixture.sessionId])
        XCTAssertTrue(ws.archivedItems.isEmpty)
        let listCalls = transport.recordedCalls.filter { $0.command == "pi.list" }
        XCTAssertEqual(listCalls.count, 1)
        let listRequest = try PiFixture.request(listCalls[0].args)
        XCTAssertEqual(listRequest["limit"] as? Int, 500)
        XCTAssertNil(listRequest["archived"])
        let archivedPage = try await ProviderWorkspaceStore.fetchProviderSummaries(
            store: store, provider: .pi, query: "", archived: true
        )
        XCTAssertTrue(archivedPage.isEmpty)
        XCTAssertEqual(transport.recordedCalls.filter { $0.command == "pi.list" }.count, 1)

        let item = try XCTUnwrap(ws.activeItems.first)
        XCTAssertTrue(item.canRename)
        XCTAssertFalse(item.canArchive)
        XCTAssertTrue(item.canDelete)

        // Detail: pi.detail with the generic request shape, rows keyed in the pi namespace
        ws.selectedKey = item.sessionKey
        await ws.fetchSessionDetail(for: item)
        XCTAssertNil(ws.errorMessage)
        let detailCall = try XCTUnwrap(transport.recordedCalls.last { $0.command == "pi.detail" })
        let detailRequest = try PiFixture.request(detailCall.args)
        XCTAssertEqual(detailRequest["sessionKey"] as? String, PiFixture.sessionId)
        XCTAssertEqual(detailRequest["limit"] as? Int, 160)
        XCTAssertEqual(ws.rows.map(\.id), ["pi:p-u1:0", "pi:p-a1:0"])
        XCTAssertEqual(ws.timelineEntries.count, 1)
        XCTAssertNil(ws.subagents)

        // Rename: pi.rename, never dsh.rename
        try await ws.performRename(item: item, newTitle: renamedTitle)
        let renameCalls = transport.recordedCalls.filter { $0.command.hasSuffix(".rename") }
        XCTAssertEqual(renameCalls.map(\.command), ["pi.rename"])
        let renameRequest = try PiFixture.request(renameCalls[0].args)
        XCTAssertEqual(renameRequest["sessionKey"] as? String, PiFixture.sessionId)
        XCTAssertEqual(renameRequest["title"] as? String, renamedTitle)
        XCTAssertEqual(ws.activeItems.first?.title, renamedTitle)

        // Archive is refused before any request leaves the app
        do {
            try await ProviderWorkspaceStore.performToggleArchiveStatic(
                store: store, provider: .pi, sessionKey: PiFixture.sessionId, currentlyArchived: false
            )
            XCTFail("Pi must not send an archive request")
        } catch {}

        // Delete: shared bulk commands carrying provider "pi", without descendants or fingerprints
        await ws.prepareBatch(operation: .delete, keys: [PiFixture.sessionId], partition: .active)
        XCTAssertNil(ws.batchPrepareError)
        XCTAssertEqual(ws.batchPreview?.provider, .pi)
        let previewCall = try XCTUnwrap(transport.recordedCalls.last { $0.command == "sessions.bulkPreview" })
        let previewRequest = try PiFixture.request(previewCall.args)
        XCTAssertEqual(previewRequest["provider"] as? String, "pi")
        XCTAssertEqual(previewRequest["operation"] as? String, "delete")
        XCTAssertEqual(previewRequest["sessionKeys"] as? [String], [PiFixture.sessionId])
        XCTAssertNil(previewRequest["includeDescendants"])

        await ws.executePreparedBatch()
        XCTAssertNil(ws.batchExecuteError)
        XCTAssertEqual(ws.batchResult?.items.map(\.status), ["succeeded"])
        let executeCall = try XCTUnwrap(transport.recordedCalls.last { $0.command == "sessions.bulkExecute" })
        let executeRequest = try PiFixture.request(executeCall.args)
        XCTAssertEqual(executeRequest["provider"] as? String, "pi")
        XCTAssertEqual(executeRequest["operation"] as? String, "delete")
        XCTAssertEqual(executeRequest["confirmed"] as? Bool, true)
        XCTAssertNil(executeRequest["includeDescendants"])
        let executeItems = try XCTUnwrap(executeRequest["items"] as? [[String: Any]])
        XCTAssertEqual(executeItems.count, 1)
        XCTAssertEqual(executeItems[0]["sessionKey"] as? String, PiFixture.sessionId)
        XCTAssertNil(executeItems[0]["fingerprint"])
        XCTAssertTrue(ws.activeItems.isEmpty)

        // Nothing leaked into another provider's namespace or into archive / restore
        let commands = transport.recordedCalls.map(\.command)
        XCTAssertFalse(commands.contains { $0.hasPrefix("dsh.") || $0.hasPrefix("antigravity.") || $0.hasPrefix("grokbot.") })
        XCTAssertFalse(commands.contains { $0.hasSuffix(".archive") || $0.hasSuffix(".restore") })
    }

    // MARK: - 2. Resume command, menu matrix and the dispatch properties that keep Pi out of the DSH fallbacks

    @MainActor
    func testPiResumeCommandMenuMatrixAndProviderDispatch() throws {
        XCTAssertEqual(
            HistoryAndResumeHelpers.piResumeCommand(cwd: "/Users/example/my repo", id: "pi-1"),
            "cd -- '/Users/example/my repo' && pi --session 'pi-1'"
        )
        XCTAssertEqual(HistoryAndResumeHelpers.piResumeCommand(cwd: "", id: "pi-1"), "pi --session 'pi-1'")
        XCTAssertEqual(
            HistoryAndResumeHelpers.piResumeCommand(cwd: "/Users/example/it's", id: "a'b"),
            "cd -- '/Users/example/it'\\''s' && pi --session 'a'\\''b'"
        )

        var copied: [String] = []
        let header = ProviderMenuMatrixBuilder.buildActions(
            provider: .pi, isHeaderMenu: true, isLocalMachine: false,
            id: "pi-1", path: PiFixture.path, cwd: PiFixture.cwd,
            archived: false,
            canRename: false, renameBlockReason: "会话占用状态不明，暂不可改名",
            canArchive: false,
            canDelete: false, deleteBlockReason: "会话正在运行，请先在 Pi 中结束后再删除",
            busy: false, latestReplyText: "最新答复",
            onRename: {}, onToggleArchive: {},
            onCopy: { text, _ in copied.append(text) }, onRevealInFinder: { _ in }, onDelete: {}
        )
        XCTAssertEqual(header.map(\.id), ["rename", "copy-reply", "copy-id", "copy-path", "copy-resume", "reveal", "delete"])
        XCTAssertEqual(header.map(\.label), ["改名", "复制答复", "复制 ID", "复制路径", "复制恢复命令", "在 Finder 中显示", "永久删除"])
        XCTAssertTrue(header[0].disabled)
        XCTAssertEqual(header[0].reason, "会话占用状态不明，暂不可改名")
        XCTAssertTrue(header[5].disabled)
        XCTAssertEqual(header[5].reason, "仅可在本机 Finder 中显示本机会话")
        XCTAssertTrue(header[6].disabled)
        XCTAssertEqual(header[6].reason, "会话正在运行，请先在 Pi 中结束后再删除")
        header[4].run()
        XCTAssertEqual(copied, ["cd -- '/Users/example/repo' && pi --session 'pi-1'"])

        XCTAssertEqual(SessionProvider.pi.rawValue, "pi")
        XCTAssertEqual(SessionProvider.pi.label, "Pi")
        XCTAssertEqual(SessionProvider.pi.brand, .pi)
        XCTAssertEqual(SessionProvider.pi.workspaceId, .pi)
        XCTAssertEqual(SessionProvider.from(workspace: .pi), .pi)
        XCTAssertEqual(WorkspaceId.pi.label, "Pi")
        let order = WorkspaceId.allCases
        XCTAssertEqual(order.firstIndex(of: .pi), order.firstIndex(of: .dsh).map { $0 + 1 })
        XCTAssertEqual(order.firstIndex(of: .probe), order.firstIndex(of: .pi).map { $0 + 1 })

        XCTAssertEqual(SessionProvider.allCases.compactMap(\.providerRPCPrefix), ["grokbot", "antigravity", "dsh", "pi"])
        XCTAssertEqual(SessionProvider.allCases.filter(\.supportsArchive), [.codex, .antigravity, .dsh])
        XCTAssertEqual(try ProviderWorkspaceStore.providerCommand(.pi, "rename"), "pi.rename")
        XCTAssertEqual(try ProviderWorkspaceStore.providerCommand(.dsh, "rename"), "dsh.rename")
        XCTAssertEqual(try ProviderWorkspaceStore.providerCommand(.antigravity, "detail"), "antigravity.detail")
        XCTAssertEqual(try ProviderWorkspaceStore.providerCommand(.grokbot, "detail"), "grokbot.detail")
        XCTAssertThrowsError(try ProviderWorkspaceStore.providerCommand(.codex, "detail"))
        for (label, prefix) in [
            ("Antigravity", "antigravity"), ("DeepSeek Harness", "dsh"), ("Grok Bot", "grokbot"), ("Pi", "pi"), ("未知", "dsh"),
        ] {
            XCTAssertEqual(SessionProvider.providerRowKeyPrefix(forLabel: label), prefix, label)
        }
        let rows = ConversationRowBuilder.buildProviderRows(
            events: [
                ProviderHistoryEvent(id: "p-u1", kind: "user_message", text: "你好"),
                ProviderHistoryEvent(id: "p-a1", kind: "assistant_message", text: "收到"),
            ],
            providerLabel: WorkspaceId.pi.label
        )
        XCTAssertEqual(rows.map(\.id), ["pi:p-u1:0", "pi:p-a1:0"])

        XCTAssertFalse(SessionBatchChunkExecutor.hasSubagentTree(provider: .pi, operation: .delete))
        XCTAssertTrue(SessionBatchChunkExecutor.hasSubagentTree(provider: .dsh, operation: .delete))
        XCTAssertFalse(SessionBatchChunkExecutor.hasSubagentTree(provider: .dsh, operation: .archive))

        let search = SessionSearchRequest(provider: .pi, scope: .thread, sessionKey: PiFixture.sessionId, query: "扩展")
        let searchJSON = try PiFixture.jsonObject(String(decoding: JSONEncoder().encode(search), as: UTF8.self))
        XCTAssertEqual(searchJSON["provider"] as? String, "pi")
        let attachment = SessionAttachmentRequest(
            provider: .pi, sessionKey: PiFixture.sessionId, messageId: "p-u1", attachmentId: "att-1"
        )
        let attachmentJSON = try PiFixture.jsonObject(String(decoding: JSONEncoder().encode(attachment), as: UTF8.self))
        XCTAssertEqual(attachmentJSON["provider"] as? String, "pi")
    }

    // MARK: - 3. A remote service without pi_sessions shows the upgrade gate and receives no pi.* request

    @MainActor
    func testLegacyRemoteWithoutPiCapabilityGatesWorkspaceProbeAndExtension() async throws {
        let legacyCapabilities = #"{"api_version":2,"host_surface":"linux_server_api","capabilities":{"threads":true,"antigravity_sessions":true,"dsh_sessions":true,"antigravity_notifications":true}}"#
        let decoded = try JSONDecoder().decode(SystemCapabilitiesResponse.self, from: Data(legacyCapabilities.utf8))
        XCTAssertFalse(decoded.capabilities.piSessions)
        XCTAssertFalse(decoded.capabilities.piNotifications)

        let suite = "com.lich13.agenthub.pi.legacy.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }

        let legacyTransport = MockRuntimeTransport { cmd, args in
            switch cmd {
            case "remote.get":
                return Data(PiFixture.remoteConnection.utf8)
            case "remote.invoke":
                if args.contains("\"system.capabilities\"") { return Data(legacyCapabilities.utf8) }
                return Data("[]".utf8)
            default:
                return Data("{}".utf8)
            }
        }
        let legacyStore = RuntimeConnectionStore(transport: legacyTransport, defaults: defaults)
        await legacyStore.bootstrap()
        XCTAssertEqual(legacyStore.target, .remote)
        XCTAssertTrue(legacyStore.capabilities.isReady)
        XCTAssertNil(legacyStore.capabilitiesError)
        XCTAssertFalse(legacyStore.capabilities.piSessions)
        XCTAssertFalse(legacyStore.capabilities.piNotifications)
        // The navigation entry stays; the workspace itself shows the upgrade prompt
        XCTAssertTrue(legacyStore.capabilities.visibleWorkspaces.contains(.pi))

        let ws = ProviderWorkspaceStore(store: legacyStore, workspace: .pi)
        XCTAssertTrue(ws.isRemoteProviderUnsupported)
        await ws.fetchSessionList()
        XCTAssertTrue(ws.activeItems.isEmpty)
        XCTAssertNil(ws.errorMessage)
        XCTAssertFalse(ProviderWorkspaceStore.isCodingProviderSupported(provider: .pi, store: legacyStore))
        XCTAssertTrue(ProviderWorkspaceStore.isCodingProviderSupported(provider: .dsh, store: legacyStore))
        let hubRows = try await ProviderWorkspaceStore.fetchProviderSummaries(
            store: legacyStore, provider: .pi, query: "", archived: false
        )
        XCTAssertTrue(hubRows.isEmpty)
        XCTAssertFalse(legacyTransport.recordedCalls.contains { $0.command.hasPrefix("pi.") || $0.args.contains("\"pi.") })

        XCTAssertFalse(legacyStore.capabilities.notificationPlatforms.contains(.pi))
        XCTAssertTrue(legacyStore.capabilities.notificationPlatforms.contains(.antigravity))
        XCTAssertFalse(legacyStore.capabilities.piExtensionAvailable(target: legacyStore.target))

        // A current remote reports both capabilities: no gate, switches and extension row available
        let currentTransport = MockRuntimeTransport { cmd, args in
            switch cmd {
            case "remote.get":
                return Data(PiFixture.remoteConnection.utf8)
            case "remote.invoke":
                if args.contains("\"system.capabilities\"") { return protocol2CapabilitiesFixture(remote: true) }
                return Data("[]".utf8)
            default:
                return Data("{}".utf8)
            }
        }
        let currentStore = RuntimeConnectionStore(transport: currentTransport, defaults: defaults)
        await currentStore.bootstrap()
        XCTAssertEqual(currentStore.target, .remote)
        XCTAssertTrue(currentStore.capabilities.piSessions)
        XCTAssertTrue(currentStore.capabilities.piNotifications)
        XCTAssertFalse(ProviderWorkspaceStore(store: currentStore, workspace: .pi).isRemoteProviderUnsupported)
        XCTAssertTrue(ProviderWorkspaceStore.isCodingProviderSupported(provider: .pi, store: currentStore))
        XCTAssertTrue(currentStore.capabilities.notificationPlatforms.contains(.pi))
        XCTAssertTrue(currentStore.capabilities.piExtensionAvailable(target: currentStore.target))

        // Before capabilities arrive, only the local host offers the extension row
        XCTAssertTrue(RuntimeCapabilityMatrix.bootstrap.piSessions)
        XCTAssertFalse(RuntimeCapabilityMatrix.bootstrap.piNotifications)
        XCTAssertTrue(RuntimeCapabilityMatrix.bootstrap.piExtensionAvailable(target: .local))
        XCTAssertFalse(RuntimeCapabilityMatrix.bootstrap.piExtensionAvailable(target: .remote))
    }

    // MARK: - 4. Probe settings from a service without notify_pi* still decode; the draft treats them as off

    func testProbeSettingsDecodeWithoutPiKeysAndDraftSaveContract() throws {
        var root = try XCTUnwrap(JSONSerialization.jsonObject(with: ProbeSettingsFixture.data) as? [String: Any])
        var notifications = try XCTUnwrap(root["notifications"] as? [String: Any])
        for key in PiFixture.notificationKeys {
            XCTAssertNotNil(notifications.removeValue(forKey: key), "fixture must carry \(key)")
        }
        root["notifications"] = notifications
        let legacy = try JSONDecoder().decode(
            ProbeSettingsView.self, from: JSONSerialization.data(withJSONObject: root)
        )
        XCTAssertNil(legacy.notifications.notifyPi)
        XCTAssertNil(legacy.notifications.notifyPiAuthorization)
        let base = ProbeSettingsDraft.from(legacy)
        XCTAssertFalse(base.notifyPi)
        XCTAssertFalse(base.notifyPiCompletion)
        XCTAssertFalse(base.notifyPiFailure)
        XCTAssertFalse(base.notifyPiReplyNeeded)
        XCTAssertFalse(base.notifyPiAuthorization)
        XCTAssertFalse(base.isPlatformEnabled(.pi))
        XCTAssertTrue(base.notifyCodex, "other providers still decode from the same payload")

        for key in PiFixture.notificationKeys { notifications[key] = true }
        root["notifications"] = notifications
        let current = ProbeSettingsDraft.from(try JSONDecoder().decode(
            ProbeSettingsView.self, from: JSONSerialization.data(withJSONObject: root)
        ))
        XCTAssertTrue(current.notifyPi)
        XCTAssertTrue(current.notifyPiCompletion)
        XCTAssertTrue(current.notifyPiFailure)
        XCTAssertTrue(current.notifyPiReplyNeeded)
        XCTAssertTrue(current.notifyPiAuthorization)

        let categories = ProbeSettingsDraft.supportedCategories(for: .pi)
        XCTAssertEqual(categories, [.completion, .replyNeeded, .authorization, .failure])
        var draft = base
        draft.setPlatformEnabled(.pi, enabled: true)
        XCTAssertTrue(draft.isPlatformEnabled(.pi))
        for category in categories {
            XCTAssertTrue(draft.isCategoryEnabled(.pi, category), "\(category)")
        }
        draft.setCategoryEnabled(.pi, .authorization, enabled: false)
        XCTAssertFalse(draft.isCategoryEnabled(.pi, .authorization))
        XCTAssertTrue(draft.isCategoryEnabled(.pi, .failure))
        XCTAssertTrue(draft.isPlatformEnabled(.pi))
        XCTAssertFalse(draft.isPlatformEnabled(.dsh), "enabling Pi must not touch DeepSeek Harness")
        XCTAssertFalse(draft.isCategoryEnabled(.dsh, .completion))

        let payload = try draft.buildSavePayload(for: .settings)
        guard case let .object(probe)? = payload["probe"], case let .object(notif)? = probe["notifications"] else {
            return XCTFail("Missing probe.notifications in settings payload")
        }
        XCTAssertEqual(notif["notify_pi"], .bool(true))
        XCTAssertEqual(notif["notify_pi_completion"], .bool(true))
        XCTAssertEqual(notif["notify_pi_failure"], .bool(true))
        XCTAssertEqual(notif["notify_pi_reply_needed"], .bool(true))
        XCTAssertEqual(notif["notify_pi_authorization"], .bool(false))
        XCTAssertEqual(notif["notify_dsh"], .bool(false))

        XCTAssertFalse(draft.subsetEquals(base, scope: .settings))
        XCTAssertTrue(draft.subsetEquals(base, scope: .ci))
        XCTAssertTrue(draft.subsetEquals(base, scope: .bark))
        var refreshed = base
        refreshed.applySubset(from: draft, scope: .settings)
        XCTAssertEqual(refreshed, draft)
    }

    // MARK: - 5. The managed extension has its own read and write commands, separate from the provider Hooks

    @MainActor
    func testPiExtensionStatusAndInstallCommandsAndArguments() async throws {
        let transport = MockRuntimeTransport { cmd, args in
            switch cmd {
            case "remote.get":
                return Data(PiFixture.localConnection.utf8)
            case "system.capabilities":
                return protocol2CapabilitiesFixture(remote: false)
            case "pi.extensionStatus":
                return Data(PiFixture.extensionStatus(installed: false).utf8)
            case "pi.extension":
                return Data(PiFixture.extensionStatus(installed: args.contains("\"install\"")).utf8)
            default:
                return Data("{}".utf8)
            }
        }
        let suite = "com.lich13.agenthub.pi.extension.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = RuntimeConnectionStore(transport: transport, defaults: defaults)
        await store.bootstrap()
        XCTAssertTrue(store.capabilities.piExtensionAvailable(target: store.target))

        let before = try await PiExtensionClient.status(store: store, at: store.revision)
        XCTAssertFalse(before.installed)
        XCTAssertEqual(before.managedCount, 0)
        XCTAssertEqual(before.configPath, PiFixture.extensionPath)
        let statusCall = try XCTUnwrap(transport.recordedCalls.last)
        XCTAssertEqual(statusCall.command, "pi.extensionStatus")
        XCTAssertTrue(try PiFixture.jsonObject(statusCall.args).isEmpty)

        let installed = try await PiExtensionClient.apply(action: "install", store: store, at: store.revision)
        XCTAssertTrue(installed.installed)
        let installCall = try XCTUnwrap(transport.recordedCalls.last)
        XCTAssertEqual(installCall.command, "pi.extension")
        XCTAssertEqual(Set(try PiFixture.jsonObject(installCall.args).keys), ["request"])
        let installRequest = try PiFixture.request(installCall.args)
        XCTAssertEqual(Set(installRequest.keys), ["action", "confirmed"])
        XCTAssertEqual(installRequest["action"] as? String, "install")
        XCTAssertEqual(installRequest["confirmed"] as? Bool, true)

        let removed = try await PiExtensionClient.apply(action: "remove", store: store, at: store.revision)
        XCTAssertFalse(removed.installed)
        let removeCall = try XCTUnwrap(transport.recordedCalls.last)
        XCTAssertEqual(removeCall.command, "pi.extension")
        let removeRequest = try PiFixture.request(removeCall.args)
        XCTAssertEqual(removeRequest["action"] as? String, "remove")
        XCTAssertEqual(removeRequest["confirmed"] as? Bool, true)

        XCTAssertFalse(transport.recordedCalls.contains { $0.command.hasPrefix("claude.hooks") })
    }
}

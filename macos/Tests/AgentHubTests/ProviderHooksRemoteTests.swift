@testable import AgentHubCore
import AppKit
import SwiftUI
import XCTest

private enum HooksFixture {
    static let localConnection = #"{"target":"local","revision":0,"sshHost":null,"configured":false,"machines":[]}"#
    static let remoteConnection = #"{"target":"remote","revision":3,"sshHost":"dev-box","configured":true,"activeMachineId":"m1","activeMachineName":"Dev Box","machines":[{"id":"m1","name":"Dev Box","sshHost":"dev-box","useSudo":false}]}"#
    /// A v2.1.45 service: everything but `provider_hooks`.
    static let legacyRemoteCapabilities = #"{"api_version":2,"host_surface":"linux_server_api","capabilities":{"threads":true,"probe":true,"antigravity_sessions":true,"dsh_sessions":true,"antigravity_notifications":true,"pi_sessions":true,"pi_notifications":true}}"#

    static func status(installed: Bool, path: String, extra: String = "") -> String {
        #"{"installed":\#(installed),"managedCount":\#(installed ? 4 : 0),"changed":false,"configPath":"\#(path)"\#(extra)}"#
    }

    static func path(for provider: String) -> String {
        switch provider {
        case "grok": "/home/example/.grok/hooks/agenthub.json"
        case "antigravity": "/home/example/.gemini/config/hooks.json"
        default: "/home/example/.claude/settings.json"
        }
    }

    static func jsonObject(_ raw: String) -> [String: Any]? {
        (try? JSONSerialization.jsonObject(with: Data(raw.utf8))) as? [String: Any]
    }

    /// The inner command and arguments a `remote.invoke` envelope forwards.
    static func forwarded(_ envelope: String) -> (command: String, args: [String: Any])? {
        guard let request = jsonObject(envelope)?["request"] as? [String: Any],
              let command = request["command"] as? String
        else { return nil }
        return (command, request["args"] as? [String: Any] ?? [:])
    }

    static func provider(_ args: String) -> String {
        (jsonObject(args)?["provider"] as? String) ?? (forwarded(args)?.args["provider"] as? String) ?? ""
    }

    /// One provider's status read, captured the way the Probe refresh collects it.
    @MainActor
    static func statusResult(provider: String, store: RuntimeConnectionStore, at revision: UInt64) async -> Result<ClaudeHooksStatus, Error> {
        do {
            return .success(try await ProviderHooksClient.status(provider: provider, store: store, at: revision))
        } catch {
            return .failure(error)
        }
    }

    static func probeResponse(_ cmd: String) -> Data? {
        switch cmd {
        case "probe.status":
            Data(#"{"available":true,"hook_status":"managed","running_count":0,"reply_needed_count":0,"recoverable_count":0}"#.utf8)
        case "probe.settings.get":
            ProbeSettingsFixture.data
        case "probe.events":
            Data(#"{"limit":10,"events":[]}"#.utf8)
        case "github.ci.status":
            Data(#"{"enabled":false,"refreshing":false,"monitored_repositories":[],"repositories":[],"runs":[]}"#.utf8)
        case "jobs.list":
            Data("[]".utf8)
        default:
            nil
        }
    }
}

final class ProviderHooksRemoteTests: XCTestCase {
    // MARK: - 1. Capability gate: local and current remotes manage Hooks; a ready legacy remote asks for an upgrade

    func testProviderHooksCapabilityDecodesAndGatesTargets() throws {
        let legacy = try JSONDecoder().decode(
            SystemCapabilitiesResponse.self, from: Data(HooksFixture.legacyRemoteCapabilities.utf8)
        )
        XCTAssertFalse(legacy.capabilities.providerHooks, "a service without provider_hooks decodes it as false")
        let legacyMatrix = RuntimeCapabilityMatrix.from(legacy)
        XCTAssertFalse(legacyMatrix.providerHooksAvailable(target: .remote))
        XCTAssertTrue(legacyMatrix.providerHooksNeedUpgrade(target: .remote))

        let current = try JSONDecoder().decode(
            SystemCapabilitiesResponse.self, from: protocol2CapabilitiesFixture(remote: true)
        )
        XCTAssertTrue(current.capabilities.providerHooks)
        let currentMatrix = RuntimeCapabilityMatrix.from(current)
        XCTAssertTrue(currentMatrix.providerHooksAvailable(target: .remote))
        XCTAssertFalse(currentMatrix.providerHooksNeedUpgrade(target: .remote))

        // Before capabilities arrive the local host still lists its Hooks; a remote shows neither rows nor the prompt
        XCTAssertTrue(RuntimeCapabilityMatrix.bootstrap.providerHooksAvailable(target: .local))
        XCTAssertFalse(RuntimeCapabilityMatrix.bootstrap.providerHooksAvailable(target: .remote))
        XCTAssertFalse(RuntimeCapabilityMatrix.bootstrap.providerHooksNeedUpgrade(target: .remote))
        XCTAssertFalse(RuntimeCapabilityMatrix.bootstrap.providerHooksNeedUpgrade(target: .local))
    }

    // MARK: - 2. disableAllHooks and a refused write carry their reasons; older services omit both fields

    func testHookStatusDisabledAndBlockedReasons() throws {
        let decoder = JSONDecoder()
        let legacy = try decoder.decode(
            ClaudeHooksStatus.self,
            from: Data(#"{"installed":true,"managedCount":4,"changed":false,"configPath":"/home/example/.claude/settings.json"}"#.utf8)
        )
        XCTAssertFalse(legacy.disabled)
        XCTAssertNil(legacy.blockedReason)
        XCTAssertFalse(legacy.installBlocked)
        XCTAssertNil(legacy.attentionLabel, "the row keeps its 已安装/未安装 chip")
        XCTAssertTrue(legacy.attentionNotes.isEmpty)

        let disabled = try decoder.decode(
            ClaudeHooksStatus.self,
            from: Data(HooksFixture.status(installed: false, path: "/home/example/.claude/settings.json", extra: #","disabled":true"#).utf8)
        )
        XCTAssertTrue(disabled.disabled)
        XCTAssertFalse(disabled.installBlocked, "disableAllHooks only explains the state; writing stays allowed")
        XCTAssertEqual(disabled.attentionLabel, "已停用")
        XCTAssertEqual(disabled.attentionNotes.count, 1)
        XCTAssertTrue(disabled.attentionNotes[0].contains("disableAllHooks"))

        let reason = "~/.gemini/config/hooks.json 中的 agenthub 分组无法确认归属，已跳过"
        let blocked = try decoder.decode(
            ClaudeHooksStatus.self,
            from: Data(HooksFixture.status(installed: false, path: "/home/example/.gemini/config/hooks.json", extra: #","blockedReason":"\#(reason)""#).utf8)
        )
        XCTAssertTrue(blocked.installBlocked, "the install button is disabled")
        XCTAssertEqual(blocked.attentionLabel, "无法写入")
        XCTAssertEqual(blocked.attentionNotes, [reason])

        let both = try decoder.decode(
            ClaudeHooksStatus.self,
            from: Data(HooksFixture.status(installed: false, path: "/home/example/.claude/settings.json", extra: #","disabled":true,"blockedReason":"\#(reason)""#).utf8)
        )
        XCTAssertEqual(both.attentionLabel, "无法写入")
        XCTAssertEqual(both.attentionNotes.first, reason, "a refused write is listed before the disabled note")
        XCTAssertEqual(both.attentionNotes.count, 2)

        let blank = try decoder.decode(
            ClaudeHooksStatus.self,
            from: Data(HooksFixture.status(installed: true, path: "/home/example/.claude/settings.json", extra: #","blockedReason":"  ""#).utf8)
        )
        XCTAssertFalse(blank.installBlocked)
        XCTAssertNil(blank.attentionLabel)
        XCTAssertTrue(blank.attentionNotes.isEmpty)
    }

    func testBlockedReasonDisablesRemoveWhileDisableAllHooksStillAllowsIt() throws {
        let decoder = JSONDecoder()
        func decode(_ raw: String) throws -> ClaudeHooksStatus {
            try decoder.decode(ClaudeHooksStatus.self, from: Data(raw.utf8))
        }
        let path = "/home/example/.claude/settings.json"
        let reason = "/home/example/.claude/settings.json 不属于服务账号，未作修改"

        // The service bails on install and remove alike while blockedReason is set, managed entries or not
        let blockedInstalled = try decode(HooksFixture.status(installed: true, path: path, extra: #","blockedReason":"\#(reason)""#))
        XCTAssertTrue(blockedInstalled.installBlocked)
        XCTAssertFalse(blockedInstalled.canRemove, "a refused write disables 移除 Hook too")
        let blockedStale = try decode(#"{"installed":false,"managedCount":2,"changed":false,"configPath":"\#(path)","blockedReason":"\#(reason)"}"#)
        XCTAssertFalse(blockedStale.canRemove, "leftover managed entries cannot be removed while the write is refused")
        let blockedAndDisabled = try decode(HooksFixture.status(installed: false, path: path, extra: #","disabled":true,"blockedReason":"\#(reason)""#))
        XCTAssertFalse(blockedAndDisabled.canRemove)

        // disableAllHooks alone keeps both writes allowed, so its managed entries can still be removed
        let disabled = try decode(#"{"installed":false,"managedCount":4,"changed":false,"configPath":"\#(path)","disabled":true}"#)
        XCTAssertFalse(disabled.installBlocked)
        XCTAssertTrue(disabled.canRemove)

        let installed = try decode(HooksFixture.status(installed: true, path: path))
        XCTAssertTrue(installed.canRemove)
        let blank = try decode(HooksFixture.status(installed: true, path: path, extra: #","blockedReason":"  ""#))
        XCTAssertTrue(blank.canRemove, "a blank reason blocks nothing")
        let absent = try decode(HooksFixture.status(installed: false, path: path))
        XCTAssertFalse(absent.canRemove, "nothing managed, nothing to remove")
    }

    // MARK: - 3. A current remote reads and writes Hooks on the remote through claude.hooksStatus / claude.hooks

    @MainActor
    func testCurrentRemoteReadsAndInstallsProviderHooksThroughRemoteInvoke() async throws {
        final class HookState: @unchecked Sendable {
            let lock = NSLock()
            var installed: Set<String> = []
        }
        let state = HookState()
        let transport = MockRuntimeTransport { cmd, args in
            switch cmd {
            case "remote.get":
                return Data(HooksFixture.remoteConnection.utf8)
            case "remote.invoke":
                guard let inner = HooksFixture.forwarded(args) else { return Data("{}".utf8) }
                let provider = inner.args["provider"] as? String ?? ""
                switch inner.command {
                case "system.capabilities":
                    return protocol2CapabilitiesFixture(remote: true)
                case "claude.hooksStatus":
                    let installed = state.lock.withLock { state.installed.contains(provider) }
                    return Data(HooksFixture.status(installed: installed, path: HooksFixture.path(for: provider)).utf8)
                case "claude.hooks":
                    let request = inner.args["request"] as? [String: Any] ?? [:]
                    let install = request["action"] as? String == "install"
                    state.lock.withLock {
                        if install { state.installed.insert(provider) } else { state.installed.remove(provider) }
                    }
                    return Data(HooksFixture.status(installed: install, path: HooksFixture.path(for: provider)).utf8)
                default:
                    return HooksFixture.probeResponse(inner.command) ?? Data("{}".utf8)
                }
            default:
                return Data("{}".utf8)
            }
        }
        let suite = "com.lich13.agenthub.hooks.remote.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = RuntimeConnectionStore(transport: transport, defaults: defaults)
        await store.bootstrap()
        XCTAssertEqual(store.target, .remote)
        XCTAssertTrue(store.capabilities.providerHooksAvailable(target: store.target))

        let before = try await ProviderHooksClient.status(provider: "grok", store: store, at: store.revision)
        XCTAssertFalse(before.installed)
        XCTAssertEqual(before.configPath, HooksFixture.path(for: "grok"))
        let statusCall = try XCTUnwrap(transport.recordedCalls.last)
        XCTAssertEqual(statusCall.command, "remote.invoke", "the Hook status is read on the selected remote")
        let statusInner = try XCTUnwrap(HooksFixture.forwarded(statusCall.args))
        XCTAssertEqual(statusInner.command, "claude.hooksStatus")
        XCTAssertEqual(Set(statusInner.args.keys), ["provider"])
        XCTAssertEqual(statusInner.args["provider"] as? String, "grok")

        let installed = try await ProviderHooksClient.apply(provider: "grok", action: "install", store: store, at: store.revision)
        XCTAssertTrue(installed.installed)
        let installCall = try XCTUnwrap(transport.recordedCalls.last)
        XCTAssertEqual(installCall.command, "remote.invoke")
        let installInner = try XCTUnwrap(HooksFixture.forwarded(installCall.args))
        XCTAssertEqual(installInner.command, "claude.hooks")
        XCTAssertEqual(Set(installInner.args.keys), ["provider", "request"])
        XCTAssertEqual(installInner.args["provider"] as? String, "grok")
        let installRequest = try XCTUnwrap(installInner.args["request"] as? [String: Any])
        XCTAssertEqual(Set(installRequest.keys), ["action", "confirmed"])
        XCTAssertEqual(installRequest["action"] as? String, "install")
        XCTAssertEqual(installRequest["confirmed"] as? Bool, true)

        let removed = try await ProviderHooksClient.apply(provider: "grok", action: "remove", store: store, at: store.revision)
        XCTAssertFalse(removed.installed)
        let removeInner = try XCTUnwrap(transport.recordedCalls.last.flatMap { HooksFixture.forwarded($0.args) })
        XCTAssertEqual(removeInner.command, "claude.hooks")
        XCTAssertEqual((removeInner.args["request"] as? [String: Any])?["action"] as? String, "remove")

        XCTAssertFalse(
            transport.recordedCalls.contains { $0.command.hasPrefix("claude.") },
            "no Hook command bypasses remote.invoke to the local host"
        )

        // The Probe panel reads every Hook provider on the remote as soon as it mounts
        let host = NSHostingView(
            rootView: ProbeWorkspaceView(store: store)
                .environment(\.agentHubPalette, DesignPalette.resolve(scheme: .light, workspace: .probe))
                .frame(width: 1084, height: 820)
        )
        let win = UnconstrainedOffscreenWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1084, height: 820),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        win.contentView = host
        defer {
            win.contentView = nil
            win.orderOut(nil)
        }
        func remoteStatusProviders() -> Set<String> {
            Set(transport.recordedCalls.compactMap { call -> String? in
                guard call.command == "remote.invoke",
                      let inner = HooksFixture.forwarded(call.args),
                      inner.command == "claude.hooksStatus"
                else { return nil }
                return inner.args["provider"] as? String
            })
        }
        let deadline = Date().addingTimeInterval(5)
        while remoteStatusProviders() != ["claude", "grok", "antigravity"], Date() < deadline {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        XCTAssertEqual(remoteStatusProviders(), ["claude", "grok", "antigravity"])
        XCTAssertFalse(transport.recordedCalls.contains { $0.command.hasPrefix("claude.") })
    }

    // MARK: - 4. A legacy remote shows the upgrade prompt and never receives a Hook command

    @MainActor
    func testLegacyRemoteWithoutProviderHooksShowsUpgradeAndSendsNoHookCommand() async throws {
        let transport = MockRuntimeTransport { cmd, args in
            switch cmd {
            case "remote.get":
                return Data(HooksFixture.remoteConnection.utf8)
            case "remote.invoke":
                guard let inner = HooksFixture.forwarded(args) else { return Data("{}".utf8) }
                if inner.command == "system.capabilities" { return Data(HooksFixture.legacyRemoteCapabilities.utf8) }
                if inner.command.hasPrefix("claude.hooks") { throw AgentHubFFIError("不支持的远程操作") }
                return HooksFixture.probeResponse(inner.command) ?? Data("{}".utf8)
            default:
                return Data("{}".utf8)
            }
        }
        let suite = "com.lich13.agenthub.hooks.legacy.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = RuntimeConnectionStore(transport: transport, defaults: defaults)
        await store.bootstrap()
        XCTAssertEqual(store.target, .remote)
        XCTAssertTrue(store.capabilities.isReady)
        XCTAssertFalse(store.capabilities.providerHooksAvailable(target: store.target))
        XCTAssertTrue(store.capabilities.providerHooksNeedUpgrade(target: store.target))

        let host = NSHostingView(
            rootView: ProbeWorkspaceView(store: store)
                .environment(\.agentHubPalette, DesignPalette.resolve(scheme: .light, workspace: .probe))
                .frame(width: 1084, height: 820)
        )
        let win = UnconstrainedOffscreenWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1084, height: 820),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        win.contentView = host
        defer {
            win.contentView = nil
            win.orderOut(nil)
        }
        func forwardedCommands() -> [String] {
            transport.recordedCalls.compactMap { HooksFixture.forwarded($0.args)?.command }
        }
        // refreshAll reads probe.status and probe.settings.get alongside the integrations it is allowed to read
        let deadline = Date().addingTimeInterval(5)
        while !(forwardedCommands().contains("probe.status") && forwardedCommands().contains("pi.extensionStatus")),
              Date() < deadline
        {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        XCTAssertTrue(forwardedCommands().contains("probe.status"), "the panel refreshed against the legacy remote")
        XCTAssertTrue(forwardedCommands().contains("pi.extensionStatus"), "Pi keeps its own capability gate")
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertFalse(
            transport.recordedCalls.contains { $0.command.hasPrefix("claude.hooks") || $0.args.contains("\"claude.hooks") },
            "a legacy remote never receives claude.hooks or claude.hooksStatus"
        )
    }

    // MARK: - 5. The local host reads all three providers with the provider-only status request

    @MainActor
    func testLocalProbeReadsHookStatusWithProviderOnlyArguments() async throws {
        let transport = MockRuntimeTransport { cmd, args in
            switch cmd {
            case "remote.get":
                return Data(HooksFixture.localConnection.utf8)
            case "system.capabilities":
                return protocol2CapabilitiesFixture(remote: false)
            case "claude.hooksStatus":
                let provider = HooksFixture.provider(args)
                return Data(HooksFixture.status(installed: provider == "grok", path: HooksFixture.path(for: provider)).utf8)
            case "pi.extensionStatus":
                return Data(HooksFixture.status(installed: false, path: "/Users/example/.pi/agent/extensions/agenthub-status.ts").utf8)
            default:
                return HooksFixture.probeResponse(cmd) ?? Data("{}".utf8)
            }
        }
        let suite = "com.lich13.agenthub.hooks.local.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = RuntimeConnectionStore(transport: transport, defaults: defaults)
        await store.bootstrap()
        XCTAssertEqual(store.target, .local)
        XCTAssertTrue(store.capabilities.providerHooksAvailable(target: store.target))

        let host = NSHostingView(
            rootView: ProbeWorkspaceView(store: store)
                .environment(\.agentHubPalette, DesignPalette.resolve(scheme: .light, workspace: .probe))
                .frame(width: 1084, height: 820)
        )
        let win = UnconstrainedOffscreenWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1084, height: 820),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        win.contentView = host
        defer {
            win.contentView = nil
            win.orderOut(nil)
        }
        func statusCalls() -> [(command: String, args: String)] {
            transport.recordedCalls.filter { $0.command == "claude.hooksStatus" }
        }
        let deadline = Date().addingTimeInterval(5)
        while Set(statusCalls().map { HooksFixture.provider($0.args) }) != ["claude", "grok", "antigravity"], Date() < deadline {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        XCTAssertEqual(Set(statusCalls().map { HooksFixture.provider($0.args) }), ["claude", "grok", "antigravity"])
        for call in statusCalls() {
            XCTAssertEqual(Set(HooksFixture.jsonObject(call.args)?.keys.map { $0 } ?? []), ["provider"], "status carries no request object")
        }
        XCTAssertFalse(transport.recordedCalls.contains { $0.command == "claude.hooks" }, "mounting the panel writes nothing")
    }

    // MARK: - 6. A slow status read issued before a confirmed install or remove never overwrites the write's result

    @MainActor
    func testSlowRemoteHookStatusReadIssuedBeforeInstallIsDroppedAfterInstallSucceeds() async throws {
        final class RemoteHooks: @unchecked Sendable {
            let lock = NSLock()
            var installed: Set<String> = []
            var holdGrokStatus = true
            var heldReads = 0
            var released = false
        }
        let state = RemoteHooks()
        let transport = MockRuntimeTransport { cmd, args in
            switch cmd {
            case "remote.get":
                return Data(HooksFixture.remoteConnection.utf8)
            case "remote.invoke":
                guard let inner = HooksFixture.forwarded(args) else { return Data("{}".utf8) }
                let provider = inner.args["provider"] as? String ?? ""
                switch inner.command {
                case "system.capabilities":
                    return protocol2CapabilitiesFixture(remote: true)
                case "claude.hooksStatus":
                    // The remote reads the file when the request arrives; its reply may land much later
                    let (installed, hold) = state.lock.withLock { () -> (Bool, Bool) in
                        let hold = provider == "grok" && state.holdGrokStatus
                        if hold { state.heldReads += 1 }
                        return (state.installed.contains(provider), hold)
                    }
                    if hold {
                        let deadline = Date().addingTimeInterval(5)
                        while !state.lock.withLock({ state.released }), Date() < deadline {
                            try await Task.sleep(nanoseconds: 10_000_000)
                        }
                    }
                    return Data(HooksFixture.status(installed: installed, path: HooksFixture.path(for: provider)).utf8)
                case "claude.hooks":
                    let request = inner.args["request"] as? [String: Any] ?? [:]
                    let install = request["action"] as? String == "install"
                    state.lock.withLock {
                        if install { state.installed.insert(provider) } else { state.installed.remove(provider) }
                    }
                    return Data(HooksFixture.status(installed: install, path: HooksFixture.path(for: provider)).utf8)
                default:
                    return HooksFixture.probeResponse(inner.command) ?? Data("{}".utf8)
                }
            default:
                return Data("{}".utf8)
            }
        }
        let suite = "com.lich13.agenthub.hooks.fence.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = RuntimeConnectionStore(transport: transport, defaults: defaults)
        await store.bootstrap()
        XCTAssertEqual(store.target, .remote)
        let rev = store.revision

        // A refresh takes its fence, then reads every provider; Grok's reply is held on the slow remote
        var rows = ProbeIntegrationStatusState()
        let refreshFence = rows.beginRead()
        let slowGrok = Task { @MainActor in
            await HooksFixture.statusResult(provider: "grok", store: store, at: rev)
        }
        let claudeRead = await HooksFixture.statusResult(provider: "claude", store: store, at: rev)
        let heldDeadline = Date().addingTimeInterval(5)
        while state.lock.withLock({ state.heldReads }) == 0, Date() < heldDeadline {
            try await Task.sleep(nanoseconds: 10_000_000)
        }
        XCTAssertEqual(state.lock.withLock { state.heldReads }, 1, "Grok's status read is in flight")

        // The confirmed install finishes while that read is still out
        let installed = try await ProviderHooksClient.apply(provider: "grok", action: "install", store: store, at: rev)
        rows.applyWrite(installed, for: "grok")
        XCTAssertEqual(rows.statuses["grok"]?.installed, true)

        state.lock.withLock { state.released = true }
        let staleGrok = await slowGrok.value
        XCTAssertEqual(try staleGrok.get().installed, false, "the slow reply carries the state from before the install")
        XCTAssertFalse(rows.applyRead(staleGrok, for: "grok", readFence: refreshFence), "a read issued before the install is dropped")
        XCTAssertEqual(rows.statuses["grok"]?.installed, true, "the row keeps the install result")
        XCTAssertFalse(rows.applyRead(.failure(AgentHubFFIError("读取超时")), for: "grok", readFence: refreshFence))
        XCTAssertNil(rows.errors["grok"], "a stale read error does not replace the install result either")
        XCTAssertTrue(rows.applyRead(claudeRead, for: "claude", readFence: refreshFence), "the same refresh still applies providers nobody wrote")
        XCTAssertEqual(rows.statuses["claude"]?.installed, false)

        // A read issued after the install applies as usual; a later remove fences that read in turn
        state.lock.withLock { state.holdGrokStatus = false }
        let nextFence = rows.beginRead()
        let freshGrok = await HooksFixture.statusResult(provider: "grok", store: store, at: rev)
        XCTAssertTrue(rows.applyRead(freshGrok, for: "grok", readFence: nextFence))
        XCTAssertEqual(rows.statuses["grok"]?.installed, true)
        let removed = try await ProviderHooksClient.apply(provider: "grok", action: "remove", store: store, at: rev)
        rows.applyWrite(removed, for: "grok")
        XCTAssertFalse(rows.applyRead(freshGrok, for: "grok", readFence: nextFence), "a read from before the remove is dropped")
        XCTAssertEqual(rows.statuses["grok"]?.installed, false, "the row keeps the remove result")
    }
}

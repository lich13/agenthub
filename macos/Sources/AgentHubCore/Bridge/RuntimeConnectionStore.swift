private enum PreferenceKey {
    static let theme = "agenthub.theme"
    static let navCollapsed = "agenthub.nav-collapsed"
    static let sessionGroupingPrefix = "agenthub.session-grouping."
}

import AppKit
import CAgentHubFFI
import Combine
import Foundation

@MainActor
public final class RuntimeConnectionStore: ObservableObject {
    public let transport: any RuntimeTransport
    private let defaults: UserDefaults

    @Published public private(set) var target: MachineTarget = .local
    @Published public private(set) var revision: UInt64 = 0
    @Published public private(set) var sshHost: String?
    @Published public private(set) var configured: Bool = false
    @Published public private(set) var activeMachineId: String?
    @Published public private(set) var activeMachineName: String?
    @Published public private(set) var machines: [RemoteMachineSummary] = []
    @Published public private(set) var ready: Bool = false
    @Published public private(set) var writes: Int = 0
    @Published public private(set) var changing: Bool = false
    @Published public var connectionError: String?

    @Published public private(set) var capabilities: RuntimeCapabilityMatrix = .bootstrap
    @Published public var capabilitiesError: String?

    @Published public var activeWorkspace: WorkspaceId = .codex
    @Published public var settingsSection: SettingsTabSection = .maintenance
    @Published public var navCollapsed: Bool
    @Published public var themeMode: ThemeMode
    @Published public private(set) var isWindowVisible: Bool = true

    public typealias BeforeMachineChangeCleanup = @Sendable @MainActor () async -> Void

    @Published public private(set) var trackedJobs: [String: JobRecord] = [:]
    private var trackedJobOrder: [String] = []
    private var jobPollingTask: Task<Void, Never>?
    private var readCleanups: [UUID: BeforeMachineChangeCleanup] = [:]

    public enum SettingsTabSection: String, Sendable {
        case maintenance
        case remote
    }

    public init(transport: any RuntimeTransport, defaults: UserDefaults = .standard) {
        self.transport = transport
        self.defaults = defaults
        self.themeMode = ThemeMode.normalize(defaults.string(forKey: PreferenceKey.theme))
        self.navCollapsed = defaults.string(forKey: PreferenceKey.navCollapsed) == "1"
        applyWindowAppearance()
    }

    public var isBusyForSwitch: Bool {
        writes > 0 || changing
    }

    public var machineScope: String {
        guard target == .remote else { return "local:" }
        if let id = activeMachineId {
            return "remote:\(id):\(sshHost ?? "")"
        }
        return "remote:\(sshHost ?? "")"
    }

    public var machineDisplayLabel: String {
        target == .local ? "本机" : (activeMachineName ?? "远程机器")
    }

    public func toggleNavCollapsed() {
        navCollapsed.toggle()
        defaults.set(navCollapsed ? "1" : "0", forKey: PreferenceKey.navCollapsed)
    }

    func sessionGrouping(for workspace: WorkspaceId) -> ProjectWorkspaceGroupingMode {
        defaults.string(forKey: PreferenceKey.sessionGroupingPrefix + workspace.rawValue)
            .flatMap(ProjectWorkspaceGroupingMode.init(rawValue:)) ?? .flat
    }

    func setSessionGrouping(_ mode: ProjectWorkspaceGroupingMode, for workspace: WorkspaceId) {
        defaults.set(mode.rawValue, forKey: PreferenceKey.sessionGroupingPrefix + workspace.rawValue)
    }

    public func setTheme(_ next: ThemeMode) {
        themeMode = next
        defaults.set(next.rawValue, forKey: PreferenceKey.theme)
        applyWindowAppearance()
    }

    public func applyWindowAppearance() {
        guard NSApp != nil else { return }
        switch themeMode {
        case .system:
            NSApp.appearance = nil
        case .dark:
            NSApp.appearance = NSAppearance(named: .darkAqua)
        case .light:
            NSApp.appearance = NSAppearance(named: .aqua)
        }
    }

    public func updateWindowState(visible: Bool) {
        guard isWindowVisible != visible else { return }
        isWindowVisible = visible
        if !visible {
            GfmLayoutCache.shared.clear()
            LucideVectorCatalog.clearImageCache()
            NotificationCenter.default.post(name: .agentHubWindowDidHide, object: self)
        }
    }

    public var hasAnyActiveModal: Bool {
        ModalPresentationRegistry.shared.hasActiveModal
    }

    public func registerBeforeMachineChange(_ cleanup: @escaping BeforeMachineChangeCleanup) -> UUID {
        let id = UUID()
        readCleanups[id] = cleanup
        return id
    }

    public func unregisterBeforeMachineChange(_ id: UUID) {
        readCleanups.removeValue(forKey: id)
    }

    public func bootstrap() async {
        do {
            let view: RemoteConnectionView = try await invokeLocal("remote.get")
            applyConnectionView(view)
            connectionError = nil
        } catch {
            connectionError = error.localizedDescription
        }
        await refreshSystemCapabilities()
    }

    public func refreshSystemCapabilities() async {
        let sourceRevision = revision
        do {
            let response: SystemCapabilitiesResponse = try await rpc("system.capabilities")
            guard revision == sourceRevision, !Task.isCancelled else { return }
            let next = RuntimeCapabilityMatrix.from(response)
            capabilities = next
            capabilitiesError = nil
            if !next.visibleWorkspaces.contains(activeWorkspace) {
                activeWorkspace = .codex
            }
        } catch {
            guard revision == sourceRevision, !Task.isCancelled else { return }
            capabilitiesError = error.localizedDescription
        }
        ready = true
    }

    private func applyConnectionView(_ view: RemoteConnectionView) {
        target = view.target
        revision = view.revision
        sshHost = view.sshHost
        configured = view.configured
        activeMachineId = view.activeMachineId
        activeMachineName = view.activeMachineName
        machines = view.machines ?? []
        ready = false
        capabilities = .bootstrap
        if view.target == .remote {
            capabilities.hostSurface = "linux_server_api"
            capabilities.grokbotSessions = false
            if activeWorkspace == .grokbot { activeWorkspace = .codex }
        }
    }

    // MARK: - Typed RPC & Machine Switching

    private static let jsonEncoder = JSONEncoder()
    private static let jsonDecoder = JSONDecoder()

    public func invokeLocal<Res: Decodable>(_ command: String, argsJSON: String = "{}") async throws -> Res {
        let data = try await transport.invokeRawJSON(command: command, argsJSON: argsJSON)
        return try Self.jsonDecoder.decode(Res.self, from: data)
    }

    public func invokeLocal<Req: Encodable, Res: Decodable>(_ command: String, args: Req) async throws -> Res {
        let encoded = try Self.jsonEncoder.encode(args)
        let argsJSON = String(data: encoded, encoding: .utf8) ?? "{}"
        return try await invokeLocal(command, argsJSON: argsJSON)
    }

    /// List and detail replies reach megabytes, so they never decode on the main actor.
    private nonisolated static func decodeInBackground<Res: Decodable & Sendable>(_ data: Data) async throws -> Res {
        try JSONDecoder().decode(Res.self, from: data)
    }

    public func rpc<Res: Decodable & Sendable>(
        _ command: String,
        args: [String: JSONValue] = [:],
        localOnly: Bool = false,
        at expectedRevision: UInt64? = nil
    ) async throws -> Res {
        try await executeRPC(command, args: args, localOnly: localOnly, at: expectedRevision)
    }

    public func rpc<Req: Encodable, Res: Decodable & Sendable>(
        _ command: String,
        args: Req,
        localOnly: Bool = false,
        allowWhileSwitching: Bool = false,
        at expectedRevision: UInt64? = nil
    ) async throws -> Res {
        try await executeRPC(
            command, args: args, localOnly: localOnly, allowWhileSwitching: allowWhileSwitching, at: expectedRevision
        )
    }

    private func executeRPC<Args: Encodable, Res: Decodable & Sendable>(
        _ command: String,
        args: Args,
        localOnly: Bool,
        allowWhileSwitching: Bool = false,
        at expectedRevision: UInt64?
    ) async throws -> Res {
        if let expectedRevision, revision != expectedRevision {
            throw AgentHubFFIError("连接已变化，已丢弃旧请求")
        }
        if changing && !allowWhileSwitching {
            throw AgentHubFFIError("连接切换中，请稍后重试")
        }
        try Task.checkCancellation()
        let capturedRevision = revision
        let forwarded = target == .remote && !localOnly
        let access = command.withCString { agenthub_ffi_command_access($0) }
        if forwarded && !access.remote {
            throw AgentHubFFIError("不支持的远程操作")
        }
        // A write stays pending until its reply is decoded, so a switch cannot discard a result it already produced.
        let isWrite = !access.read_only
        if isWrite { writes += 1 }
        defer { if isWrite { writes = max(0, writes - 1) } }

        func ensureCurrent() throws {
            if capturedRevision != revision {
                throw AgentHubFFIError("连接已变化，已丢弃旧响应")
            }
            if !isWrite { try Task.checkCancellation() }
        }

        let encodedArgs = forwarded
            ? try Self.jsonEncoder.encode(RemoteInvokeEnvelope(
                request: RemoteInvokeRequest(revision: capturedRevision, command: command, args: args)
            ))
            : try Self.jsonEncoder.encode(args)
        let data = try await transport.invokeRawJSON(
            command: forwarded ? "remote.invoke" : command,
            argsJSON: String(data: encodedArgs, encoding: .utf8) ?? "{}"
        )
        try ensureCurrent()
        let response: Res = try await Self.decodeInBackground(data)
        try ensureCurrent()
        return response
    }

    private func runBeforeMachineChangeCleanups(_ cleanups: [BeforeMachineChangeCleanup]) async {
        await withTaskGroup(of: Void.self) { group in
            for fn in cleanups { group.addTask { await fn() } }
        }
    }

    private func changeConnection<Req: Encodable, Res: Decodable>(
        _ command: String,
        request: Req,
        updatesState: Bool = true
    ) async throws -> Res {
        if isBusyForSwitch {
            throw AgentHubFFIError("操作进行中，请稍后切换")
        }
        let res: Res
        do {
            changing = true
            defer { changing = false }
            if updatesState && !readCleanups.isEmpty {
                // A pending scan start must return its ID before the source channel disconnects.
                await runBeforeMachineChangeCleanups(Array(readCleanups.values))
            }
            res = try await invokeLocal(command, args: RPCRequestEnvelope(request: request))
            if updatesState, let view = res as? RemoteConnectionView {
                GfmLayoutCache.shared.clear()
                applyConnectionView(view)
                connectionError = nil
                capabilitiesError = nil
                jobPollingTask?.cancel()
                jobPollingTask = nil
                trackedJobs.removeAll()
                trackedJobOrder.removeAll()
            }
        }
        if updatesState { await refreshSystemCapabilities() }
        return res
    }

    public func selectMachine(target nextTarget: MachineTarget, machineId: String? = nil) async throws {
        if nextTarget == .local && target == .local { return }
        struct SelectionReq: Encodable {
            let revision: UInt64
            let target: MachineTarget
            let machineId: String?
        }
        let _: RemoteConnectionView = try await changeConnection(
            "remote.select",
            request: SelectionReq(revision: revision, target: nextTarget, machineId: machineId)
        )
    }

    public func saveRemoteMachine(_ creds: RemoteConnectionCredentials) async throws -> RemoteConnectionView {
        try await changeConnection("remote.save", request: creds)
    }

    public func installRemoteMachine(_ creds: RemoteConnectionCredentials) async throws -> RemoteConnectionView {
        try await changeConnection("remote.install", request: creds)
    }

    public func removeRemoteMachine(machineId: String?) async throws -> RemoteConnectionView {
        struct RemoveReq: Encodable {
            let revision: UInt64
            let machineId: String?
        }
        return try await changeConnection("remote.remove", request: RemoveReq(revision: revision, machineId: machineId))
    }

    public func deleteSshHost(alias: String) async throws -> RemoteConnectionView {
        struct DeleteReq: Encodable {
            let revision: UInt64
            let alias: String
        }
        return try await changeConnection("remote.sshDelete", request: DeleteReq(revision: revision, alias: alias))
    }

    public func listSshHosts() async throws -> [String] {
        let rows: [SshHostItem] = try await invokeLocal("remote.sshHosts")
        return rows.map(\.alias)
    }

    // MARK: - Background Started-Job Tracking (continues at 2s even when window is hidden)

    public func trackStartedJob(_ jobId: String?) {
        guard let jobId, !jobId.isEmpty else { return }
        if !trackedJobOrder.contains(jobId) {
            trackedJobOrder.append(jobId)
        }
        startJobPollingIfNeeded()
    }

    public func isTrackedJobActive(_ id: String) -> Bool {
        if let job = trackedJobs[id] {
            return !job.isTerminal
        }
        return trackedJobOrder.contains(id)
    }

    private static func missingTrackedJobRecord(id: String, previous: JobRecord?) -> JobRecord {
        let nowSec = Int64(Date().timeIntervalSince1970)
        return JobRecord(
            id: id,
            kind: previous?.kind ?? "missing",
            status: "failed",
            title: previous?.title ?? id,
            startedAt: previous?.startedAt ?? nowSec,
            finishedAt: previous?.finishedAt ?? nowSec,
            exitCode: previous?.exitCode,
            output: previous?.output,
            error: "作业记录不存在或已清理",
            failureAnalysis: previous?.failureAnalysis
        )
    }

    private func startJobPollingIfNeeded() {
        guard jobPollingTask == nil else { return }
        let sourceRevision = revision
        jobPollingTask = Task { @MainActor [weak self] in
            while let self, !Task.isCancelled {
                let activeIds = self.trackedJobOrder.filter { id in
                    guard let existing = self.trackedJobs[id] else { return true }
                    return !existing.isTerminal
                }
                if activeIds.isEmpty {
                    self.jobPollingTask = nil
                    return
                }
                for id in activeIds {
                    guard self.revision == sourceRevision, !Task.isCancelled else { return }
                    do {
                        let job: JobRecord? = try await self.rpc(
                            "jobs.detail",
                            args: ["id": .string(id), "includeOutput": .bool(false)],
                            at: sourceRevision
                        )
                        if let job {
                            if self.trackedJobs[id] != job {
                                self.trackedJobs[id] = job
                            }
                            if job.isTerminal {
                                self.trackedJobOrder.removeAll { $0 == id }
                            }
                        } else {
                            self.trackedJobs[id] = Self.missingTrackedJobRecord(
                                id: id,
                                previous: self.trackedJobs[id]
                            )
                            self.trackedJobOrder.removeAll { $0 == id }
                        }
                    } catch {
                        let lower = error.localizedDescription.lowercased()
                        if lower.contains("job not found") {
                            self.trackedJobs[id] = Self.missingTrackedJobRecord(
                                id: id,
                                previous: self.trackedJobs[id]
                            )
                            self.trackedJobOrder.removeAll { $0 == id }
                        }
                    }
                }
                try? await Task.sleep(nanoseconds: 2_000_000_000)
            }
        }
    }
}

struct RPCRequestEnvelope<T: Encodable>: Encodable {
    let request: T
}

private struct RemoteInvokeRequest<Args: Encodable>: Encodable {
    let revision: UInt64
    let command: String
    let args: Args
}

private struct RemoteInvokeEnvelope<Args: Encodable>: Encodable {
    let request: RemoteInvokeRequest<Args>
}

extension Notification.Name {
    static let agentHubWindowDidHide = Notification.Name("agenthub.windowDidHide")
}

import Foundation

// MARK: - Probe Status, Settings & Draft Validation

public struct ProbeLiveSession: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var sessionKey: String?
    public var provider: String?
    public var bucket: String?
    public var title: String?
    public var cwd: String?

    enum CodingKeys: String, CodingKey {
        case id
        case sessionKey = "session_key"
        case provider, bucket, title, cwd
    }

    public var uniqueKey: String {
        "\(provider ?? "codex"):\(sessionKey ?? id):\(bucket ?? "live")"
    }
}

public struct ProviderNotificationRuntimeStats: Codable, Equatable, Sendable {
    public var provider: String
    public var streams: Int
}

public struct ProbeStatus: Codable, Equatable, Sendable {
    public var available: Bool?
    public var error: String?
    public var hostLabel: String?
    public var hookStatus: String?
    public var errorMonitorIncidentCount: Int?
    public var codexHome: String?
    public var codexHooksPath: String?
    public var dshSessionsPath: String?
    public var actualCommands: [String]?
    public var staleCommandCount: Int?
    public var discoveryWarnings: [String]?
    public var activeSessions: [ProbeLiveSession]?
    public var providerNotifications: [ProviderNotificationRuntimeStats]?

    enum CodingKeys: String, CodingKey {
        case available
        case error
        case hostLabel = "host_label"
        case hookStatus = "hook_status"
        case errorMonitorIncidentCount = "error_monitor_incident_count"
        case codexHome = "codex_home"
        case codexHooksPath = "codex_hooks_path"
        case dshSessionsPath = "dsh_sessions_path"
        case actualCommands = "actual_commands"
        case staleCommandCount = "stale_command_count"
        case discoveryWarnings = "discovery_warnings"
        case activeSessions = "active_sessions"
        case providerNotifications = "provider_notifications"
    }
}

public struct ProbeSettingsView: Codable, Equatable, Sendable {
    public struct Codex: Codable, Equatable, Sendable {
        public var configuredCodexHome: String?
        public var workspace: String
        public var hostLabel: String

        enum CodingKeys: String, CodingKey {
            case configuredCodexHome = "configured_codex_home"
            case workspace
            case hostLabel = "host_label"
        }
    }

    public struct Probe: Codable, Equatable, Sendable {
        public var enabled: Bool
        public var pollSeconds: Int
        public var recentLimit: Int
        public var hooks: Hooks
        public var observability: Observability
        public var errorMonitor: ErrorMonitor

        enum CodingKeys: String, CodingKey {
            case enabled
            case pollSeconds = "poll_seconds"
            case recentLimit = "recent_limit"
            case hooks
            case observability
            case errorMonitor = "error_monitor"
        }
    }

    public struct Hooks: Codable, Equatable, Sendable {
        public var manageStopHook: Bool
        public var clearAccountScope: Bool

        enum CodingKeys: String, CodingKey {
            case manageStopHook = "manage_stop_hook"
            case clearAccountScope = "clear_account_scope"
        }
    }

    public struct Observability: Codable, Equatable, Sendable {
        public var eventRetentionDays: Int
        public var hookEventMaxLines: Int
        public var hookCooldownMaxLines: Int
        public var logMaxBytes: Int

        enum CodingKeys: String, CodingKey {
            case eventRetentionDays = "event_retention_days"
            case hookEventMaxLines = "hook_event_max_lines"
            case hookCooldownMaxLines = "hook_cooldown_max_lines"
            case logMaxBytes = "log_max_bytes"
        }

        public init(
            eventRetentionDays: Int,
            hookEventMaxLines: Int = 500,
            hookCooldownMaxLines: Int = 1000,
            logMaxBytes: Int = 5 * 1024 * 1024
        ) {
            self.eventRetentionDays = eventRetentionDays
            self.hookEventMaxLines = hookEventMaxLines
            self.hookCooldownMaxLines = hookCooldownMaxLines
            self.logMaxBytes = logMaxBytes
        }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            eventRetentionDays = try c.decode(Int.self, forKey: .eventRetentionDays)
            hookEventMaxLines = try c.decodeIfPresent(Int.self, forKey: .hookEventMaxLines) ?? 500
            hookCooldownMaxLines = try c.decodeIfPresent(Int.self, forKey: .hookCooldownMaxLines) ?? 1000
            logMaxBytes = try c.decodeIfPresent(Int.self, forKey: .logMaxBytes) ?? (5 * 1024 * 1024)
        }
    }

    public struct ErrorMonitor: Codable, Equatable, Sendable {
        public var enabled: Bool
    }

    public struct Notifications: Codable, Equatable, Sendable {
        public var deviceKeyConfigured: Bool
        public var serverUrl: String
        public var enabled: Bool
        public var sound: String?
        public var group: String
        public var url: String?
        public var notifyCompletion: Bool
        public var notifyReplyNeeded: Bool
        public var notifyRecoverable: Bool
        public var notifyCodex: Bool
        public var notifyGrok: Bool
        public var notifyGrokbot: Bool
        public var notifyGithubCi: Bool
        public var githubCiRepositories: [String]
        public var githubCiFilterBots: Bool
        public var notifyGrokCompletion: Bool
        public var notifyGrokFailure: Bool
        public var notifyGrokReplyNeeded: Bool
        public var notifyClaudeReplyNeeded: Bool
        public var notifyClaudeFailure: Bool
        public var notifyClaudeCompletion: Bool
        public var notifyClaude: Bool
        public var notifyAntigravity: Bool
        public var notifyAntigravityCompletion: Bool
        public var notifyAntigravityFailure: Bool
        public var notifyAntigravityReplyNeeded: Bool
        public var notifyAntigravityAuthorization: Bool
        public var notifyDsh: Bool
        public var notifyDshCompletion: Bool
        public var notifyDshFailure: Bool
        public var notifyDshReplyNeeded: Bool
        public var notifyDshAuthorization: Bool
        // Services older than the Pi notification keys omit them; a missing key reads as off.
        public var notifyPi: Bool?
        public var notifyPiCompletion: Bool?
        public var notifyPiFailure: Bool?
        public var notifyPiReplyNeeded: Bool?
        public var notifyPiAuthorization: Bool?

        enum CodingKeys: String, CodingKey {
            case deviceKeyConfigured = "device_key_configured"
            case serverUrl = "server_url"
            case enabled
            case sound
            case group
            case url
            case notifyCompletion = "notify_completion"
            case notifyReplyNeeded = "notify_reply_needed"
            case notifyRecoverable = "notify_recoverable"
            case notifyCodex = "notify_codex"
            case notifyGrok = "notify_grok"
            case notifyGrokbot = "notify_grokbot"
            case notifyGithubCi = "notify_github_ci"
            case githubCiRepositories = "github_ci_repositories"
            case githubCiFilterBots = "github_ci_filter_bots"
            case notifyGrokCompletion = "notify_grok_completion"
            case notifyGrokFailure = "notify_grok_failure"
            case notifyGrokReplyNeeded = "notify_grok_reply_needed"
            case notifyClaudeReplyNeeded = "notify_claude_reply_needed"
            case notifyClaudeFailure = "notify_claude_failure"
            case notifyClaudeCompletion = "notify_claude_completion"
            case notifyClaude = "notify_claude"
            case notifyAntigravity = "notify_antigravity"
            case notifyAntigravityCompletion = "notify_antigravity_completion"
            case notifyAntigravityFailure = "notify_antigravity_failure"
            case notifyAntigravityReplyNeeded = "notify_antigravity_reply_needed"
            case notifyAntigravityAuthorization = "notify_antigravity_authorization"
            case notifyDsh = "notify_dsh"
            case notifyDshCompletion = "notify_dsh_completion"
            case notifyDshFailure = "notify_dsh_failure"
            case notifyDshReplyNeeded = "notify_dsh_reply_needed"
            case notifyDshAuthorization = "notify_dsh_authorization"
            case notifyPi = "notify_pi"
            case notifyPiCompletion = "notify_pi_completion"
            case notifyPiFailure = "notify_pi_failure"
            case notifyPiReplyNeeded = "notify_pi_reply_needed"
            case notifyPiAuthorization = "notify_pi_authorization"
        }
    }

    public var codex: Codex
    public var probe: Probe
    public var notifications: Notifications
}

public enum ProbeSettingsSaveScope: String, CaseIterable, Sendable {
    case ci
    case settings
    case bark
}

public enum ProbeEventCategory: String, CaseIterable, Hashable, Sendable {
    case completion
    case replyNeeded
    case authorization
    case failure

    public var label: String {
        switch self {
        case .completion: "完成"
        case .replyNeeded: "需回复"
        case .authorization: "需授权"
        case .failure: "失败"
        }
    }
}

public struct ProbeSettingsDraft: Equatable, Sendable {
    public var codexHome: String
    public var hostLabel: String

    public var probeEnabled: Bool
    public var errorMonitorEnabled: Bool

    // Raw string drafts preserve intermediate typing & IME composition.
    public var pollSecondsText: String
    public var recentLimitText: String
    public var eventRetentionDaysText: String

    public var barkEnabled: Bool
    public var barkServerUrl: String
    public var barkDeviceKey: String
    public var barkDeviceKeyConfigured: Bool

    public var notifyCompletion: Bool
    public var notifyReplyNeeded: Bool
    public var notifyRecoverable: Bool
    public var notifyCodex: Bool
    public var notifyGrok: Bool
    public var notifyGrokCompletion: Bool
    public var notifyGrokFailure: Bool
    public var notifyGrokReplyNeeded: Bool
    public var notifyGrokbot: Bool
    public var notifyClaude: Bool
    public var notifyClaudeCompletion: Bool
    public var notifyClaudeFailure: Bool
    public var notifyClaudeReplyNeeded: Bool
    public var notifyAntigravity: Bool
    public var notifyAntigravityCompletion: Bool
    public var notifyAntigravityFailure: Bool
    public var notifyAntigravityReplyNeeded: Bool
    public var notifyAntigravityAuthorization: Bool
    public var notifyDsh: Bool
    public var notifyDshCompletion: Bool
    public var notifyDshFailure: Bool
    public var notifyDshReplyNeeded: Bool
    public var notifyDshAuthorization: Bool
    public var notifyPi: Bool
    public var notifyPiCompletion: Bool
    public var notifyPiFailure: Bool
    public var notifyPiReplyNeeded: Bool
    public var notifyPiAuthorization: Bool

    public var notifyGithubCi: Bool
    public var githubCiRepositories: [String]
    public var githubCiFilterBots: Bool

    public static func from(_ view: ProbeSettingsView) -> ProbeSettingsDraft {
        let codex = view.codex
        let probe = view.probe
        let obs = probe.observability
        let notif = view.notifications

        return ProbeSettingsDraft(
            codexHome: codex.configuredCodexHome ?? "",
            hostLabel: codex.hostLabel,
            probeEnabled: probe.enabled,
            errorMonitorEnabled: probe.errorMonitor.enabled,
            pollSecondsText: String(probe.pollSeconds),
            recentLimitText: String(probe.recentLimit),
            eventRetentionDaysText: String(obs.eventRetentionDays),
            barkEnabled: notif.enabled,
            barkServerUrl: notif.serverUrl,
            barkDeviceKey: "",
            barkDeviceKeyConfigured: notif.deviceKeyConfigured,
            notifyCompletion: notif.notifyCompletion,
            notifyReplyNeeded: notif.notifyReplyNeeded,
            notifyRecoverable: notif.notifyRecoverable,
            notifyCodex: notif.notifyCodex,
            notifyGrok: notif.notifyGrok,
            notifyGrokCompletion: notif.notifyGrokCompletion,
            notifyGrokFailure: notif.notifyGrokFailure,
            notifyGrokReplyNeeded: notif.notifyGrokReplyNeeded,
            notifyGrokbot: notif.notifyGrokbot,
            notifyClaude: notif.notifyClaude,
            notifyClaudeCompletion: notif.notifyClaudeCompletion,
            notifyClaudeFailure: notif.notifyClaudeFailure,
            notifyClaudeReplyNeeded: notif.notifyClaudeReplyNeeded,
            notifyAntigravity: notif.notifyAntigravity,
            notifyAntigravityCompletion: notif.notifyAntigravityCompletion,
            notifyAntigravityFailure: notif.notifyAntigravityFailure,
            notifyAntigravityReplyNeeded: notif.notifyAntigravityReplyNeeded,
            notifyAntigravityAuthorization: notif.notifyAntigravityAuthorization,
            notifyDsh: notif.notifyDsh,
            notifyDshCompletion: notif.notifyDshCompletion,
            notifyDshFailure: notif.notifyDshFailure,
            notifyDshReplyNeeded: notif.notifyDshReplyNeeded,
            notifyDshAuthorization: notif.notifyDshAuthorization,
            notifyPi: notif.notifyPi ?? false,
            notifyPiCompletion: notif.notifyPiCompletion ?? false,
            notifyPiFailure: notif.notifyPiFailure ?? false,
            notifyPiReplyNeeded: notif.notifyPiReplyNeeded ?? false,
            notifyPiAuthorization: notif.notifyPiAuthorization ?? false,
            notifyGithubCi: notif.notifyGithubCi,
            githubCiRepositories: notif.githubCiRepositories,
            githubCiFilterBots: notif.githubCiFilterBots
        )
    }

    public static func supportedCategories(for platform: SessionProvider) -> [ProbeEventCategory] {
        switch platform {
        case .codex, .claudeCode, .grok:
            [.completion, .replyNeeded, .failure]
        case .antigravity, .dsh, .pi:
            [.completion, .replyNeeded, .authorization, .failure]
        case .grokbot:
            []
        }
    }

    private static func platformSwitch(_ platform: SessionProvider) -> WritableKeyPath<ProbeSettingsDraft, Bool> {
        switch platform {
        case .codex: \.notifyCodex
        case .claudeCode: \.notifyClaude
        case .grok: \.notifyGrok
        case .grokbot: \.notifyGrokbot
        case .antigravity: \.notifyAntigravity
        case .dsh: \.notifyDsh
        case .pi: \.notifyPi
        }
    }

    private static func categorySwitch(
        _ platform: SessionProvider,
        _ category: ProbeEventCategory
    ) -> WritableKeyPath<ProbeSettingsDraft, Bool>? {
        switch (platform, category) {
        case (.codex, .completion): \.notifyCompletion
        case (.codex, .replyNeeded): \.notifyReplyNeeded
        case (.codex, .failure): \.notifyRecoverable
        case (.claudeCode, .completion): \.notifyClaudeCompletion
        case (.claudeCode, .replyNeeded): \.notifyClaudeReplyNeeded
        case (.claudeCode, .failure): \.notifyClaudeFailure
        case (.grok, .completion): \.notifyGrokCompletion
        case (.grok, .replyNeeded): \.notifyGrokReplyNeeded
        case (.grok, .failure): \.notifyGrokFailure
        case (.antigravity, .completion): \.notifyAntigravityCompletion
        case (.antigravity, .replyNeeded): \.notifyAntigravityReplyNeeded
        case (.antigravity, .authorization): \.notifyAntigravityAuthorization
        case (.antigravity, .failure): \.notifyAntigravityFailure
        case (.dsh, .completion): \.notifyDshCompletion
        case (.dsh, .replyNeeded): \.notifyDshReplyNeeded
        case (.dsh, .authorization): \.notifyDshAuthorization
        case (.dsh, .failure): \.notifyDshFailure
        case (.pi, .completion): \.notifyPiCompletion
        case (.pi, .replyNeeded): \.notifyPiReplyNeeded
        case (.pi, .authorization): \.notifyPiAuthorization
        case (.pi, .failure): \.notifyPiFailure
        case (.codex, .authorization), (.claudeCode, .authorization), (.grok, .authorization), (.grokbot, _): nil
        }
    }

    /// Returns the raw per-platform master switch so turning off the last sub-category pill
    /// never hides the inline category bar or prevents turning a single category back on.
    public func isPlatformEnabled(_ platform: SessionProvider) -> Bool {
        self[keyPath: Self.platformSwitch(platform)]
    }

    public mutating func setPlatformEnabled(_ platform: SessionProvider, enabled: Bool) {
        self[keyPath: Self.platformSwitch(platform)] = enabled
        let categories = Self.supportedCategories(for: platform)
        if enabled && !categories.contains(where: { isCategoryEnabled(platform, $0) }) {
            categories.forEach { setCategoryEnabled(platform, $0, enabled: true) }
        }
    }

    public func isCategoryEnabled(_ platform: SessionProvider, _ category: ProbeEventCategory) -> Bool {
        Self.categorySwitch(platform, category).map { self[keyPath: $0] } ?? false
    }

    public mutating func setCategoryEnabled(
        _ platform: SessionProvider,
        _ category: ProbeEventCategory,
        enabled: Bool
    ) {
        if let path = Self.categorySwitch(platform, category) { self[keyPath: path] = enabled }
    }

    public func validationErrors(for scope: ProbeSettingsSaveScope = .settings) -> [String] {
        guard scope == .settings else { return [] }
        var errors: [String] = []
        func checkInt(_ raw: String, label: String, min: Int, max: Int) {
            guard let v = Int(raw.trimmingCharacters(in: .whitespaces)), v >= min, v <= max else {
                errors.append("\(label)须为 \(min) 到 \(max) 之间的整数")
                return
            }
        }
        checkInt(pollSecondsText, label: "轮询秒数", min: 5, max: 3600)
        checkInt(recentLimitText, label: "最近事件数", min: 1, max: 500)
        checkInt(eventRetentionDaysText, label: "通知事件保留天数", min: 1, max: 3650)

        if hostLabel.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            errors.append("主机标签不能为空")
        }
        return errors
    }

    public func buildSavePayload(
        for scope: ProbeSettingsSaveScope = .settings,
        submittedDeviceKey: String? = nil
    ) throws -> [String: JSONValue] {
        let errs = validationErrors(for: scope)
        if let first = errs.first {
            throw NSError(domain: "AgentHubProbe", code: 1, userInfo: [NSLocalizedDescriptionKey: first])
        }
        switch scope {
        case .ci:
            return [
                "probe": .object([
                    "notifications": .object([
                        "notify_github_ci": .bool(notifyGithubCi),
                        "github_ci_repositories": .array(
                            githubCiRepositories.map { .string($0.trimmingCharacters(in: .whitespacesAndNewlines)) }
                        ),
                        "github_ci_filter_bots": .bool(githubCiFilterBots),
                    ]),
                ]),
            ]
        case .bark:
            let key = (submittedDeviceKey ?? barkDeviceKey).trimmingCharacters(in: .whitespacesAndNewlines)
            var notifObj: [String: JSONValue] = [
                "enabled": .bool(barkEnabled),
                "server_url": .string(barkServerUrl.trimmingCharacters(in: .whitespacesAndNewlines)),
            ]
            if !key.isEmpty {
                notifObj["device_key"] = .string(key)
            }
            return [
                "probe": .object([
                    "notifications": .object(notifObj),
                ]),
            ]
        case .settings:
            let pollSeconds = Int(pollSecondsText.trimmingCharacters(in: .whitespaces)) ?? 15
            let recentLimit = Int(recentLimitText.trimmingCharacters(in: .whitespaces)) ?? 50
            let retentionDays = Int(eventRetentionDaysText.trimmingCharacters(in: .whitespaces)) ?? 2

            let trimmedHome = codexHome.trimmingCharacters(in: .whitespacesAndNewlines)
            let homePatch: JSONValue = (trimmedHome.isEmpty || trimmedHome.lowercased() == "auto") ? .null : .string(trimmedHome)

            let notifObj: [String: JSONValue] = [
                "notify_completion": .bool(notifyCompletion),
                "notify_reply_needed": .bool(notifyReplyNeeded),
                "notify_recoverable": .bool(notifyRecoverable),
                "notify_codex": .bool(notifyCodex),
                "notify_grok": .bool(notifyGrok),
                "notify_grokbot": .bool(notifyGrokbot),
                "notify_grok_completion": .bool(notifyGrokCompletion),
                "notify_grok_failure": .bool(notifyGrokFailure),
                "notify_grok_reply_needed": .bool(notifyGrokReplyNeeded),
                "notify_claude": .bool(notifyClaude),
                "notify_claude_completion": .bool(notifyClaudeCompletion),
                "notify_claude_failure": .bool(notifyClaudeFailure),
                "notify_claude_reply_needed": .bool(notifyClaudeReplyNeeded),
                "notify_antigravity": .bool(notifyAntigravity),
                "notify_antigravity_completion": .bool(notifyAntigravityCompletion),
                "notify_antigravity_failure": .bool(notifyAntigravityFailure),
                "notify_antigravity_reply_needed": .bool(notifyAntigravityReplyNeeded),
                "notify_antigravity_authorization": .bool(notifyAntigravityAuthorization),
                "notify_dsh": .bool(notifyDsh),
                "notify_dsh_completion": .bool(notifyDshCompletion),
                "notify_dsh_failure": .bool(notifyDshFailure),
                "notify_dsh_reply_needed": .bool(notifyDshReplyNeeded),
                "notify_dsh_authorization": .bool(notifyDshAuthorization),
                "notify_pi": .bool(notifyPi),
                "notify_pi_completion": .bool(notifyPiCompletion),
                "notify_pi_failure": .bool(notifyPiFailure),
                "notify_pi_reply_needed": .bool(notifyPiReplyNeeded),
                "notify_pi_authorization": .bool(notifyPiAuthorization),
            ]

            return [
                "codex": .object([
                    "home": homePatch,
                    "host_label": .string(hostLabel.trimmingCharacters(in: .whitespacesAndNewlines)),
                ]),
                "probe": .object([
                    "enabled": .bool(probeEnabled),
                    "poll_seconds": .number(Double(pollSeconds)),
                    "recent_limit": .number(Double(recentLimit)),
                    "error_monitor": .object(["enabled": .bool(errorMonitorEnabled)]),
                    "notifications": .object(notifObj),
                    "observability": .object([
                        "event_retention_days": .number(Double(retentionDays)),
                    ]),
                ]),
            ]
        }
    }

    /// Two drafts agree on a scope when taking that scope from the other one changes nothing.
    public func subsetEquals(_ other: ProbeSettingsDraft, scope: ProbeSettingsSaveScope) -> Bool {
        var merged = self
        merged.applySubset(from: other, scope: scope)
        return merged == self
    }

    public mutating func applySubset(from refreshed: ProbeSettingsDraft, scope: ProbeSettingsSaveScope) {
        switch scope {
        case .ci:
            notifyGithubCi = refreshed.notifyGithubCi
            githubCiRepositories = refreshed.githubCiRepositories
            githubCiFilterBots = refreshed.githubCiFilterBots
        case .bark:
            barkEnabled = refreshed.barkEnabled
            barkServerUrl = refreshed.barkServerUrl
            barkDeviceKey = refreshed.barkDeviceKey
            barkDeviceKeyConfigured = refreshed.barkDeviceKeyConfigured
        case .settings:
            // Everything the two panels above do not own.
            var next = refreshed
            next.applySubset(from: self, scope: .ci)
            next.applySubset(from: self, scope: .bark)
            self = next
        }
    }
}

// MARK: - Probe Events & Claude Hooks

public struct ProbeEventItem: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var kind: String?
    public var provider: String?
    public var title: String?
    public var message: String?
    public var summary: String?
    public var reason: String?
    public var source: String?
    public var threadId: String?
    public var barkStatus: String?
    public var dedupeStatus: String?
    public var dedupeKey: String?
    public var createdAt: Int64?
    public var payload: [String: JSONValue]?

    enum CodingKeys: String, CodingKey {
        case id, kind, provider, title, message, summary, reason, source, payload
        case threadId = "thread_id"
        case barkStatus = "bark_status"
        case dedupeStatus = "dedupe_status"
        case dedupeKey = "dedupe_key"
        case createdAt = "created_at"
    }

    public init(
        id: String,
        kind: String? = nil,
        provider: String? = nil,
        title: String? = nil,
        message: String? = nil,
        summary: String? = nil,
        reason: String? = nil,
        source: String? = nil,
        threadId: String? = nil,
        barkStatus: String? = nil,
        dedupeStatus: String? = nil,
        dedupeKey: String? = nil,
        createdAt: Int64? = nil,
        payload: [String: JSONValue]? = nil
    ) {
        self.id = id
        self.kind = kind
        self.provider = provider
        self.title = title
        self.message = message
        self.summary = summary
        self.reason = reason
        self.source = source
        self.threadId = threadId
        self.barkStatus = barkStatus
        self.dedupeStatus = dedupeStatus
        self.dedupeKey = dedupeKey
        self.createdAt = createdAt
        self.payload = payload
    }
}

public struct ProbeEventsResponse: Codable, Equatable, Sendable {
    public var events: [ProbeEventItem]
    public var limit: Int?
}

public struct ClaudeHooksStatus: Codable, Equatable, Sendable {
    public var installed: Bool
    public var managedCount: Int
    public var configPath: String?
    /// Claude Code `disableAllHooks: true` switches every Hook off; services before v2.1.46 omit it.
    public var disabled = false
    /// Why the service refuses to write here, such as an ownership conflict or a read-only mount.
    public var blockedReason: String?

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        installed = try c.decode(Bool.self, forKey: .installed)
        managedCount = try c.decode(Int.self, forKey: .managedCount)
        configPath = try c.decodeIfPresent(String.self, forKey: .configPath)
        disabled = try c.decodeIfPresent(Bool.self, forKey: .disabled) ?? false
        blockedReason = try c.decodeIfPresent(String.self, forKey: .blockedReason)
    }
}

// MARK: - GitHub CI Snapshot & Pure Domain Functions

public struct GithubCiAccount: Codable, Equatable, Sendable {
    public var id: UInt64
    public var login: String
}

public struct GithubCiRepository: Codable, Equatable, Identifiable, Sendable {
    public var id: UInt64
    public var fullName: String
    public var archived: Bool

    enum CodingKeys: String, CodingKey {
        case id
        case fullName = "full_name"
        case archived
    }

    public init(id: UInt64, fullName: String, archived: Bool = false) {
        self.id = id
        self.fullName = fullName
        self.archived = archived
    }
}

public struct GithubCiRun: Codable, Equatable, Identifiable, Sendable {
    public var id: UInt64
    public var repositoryId: UInt64
    public var repositoryName: String
    public var name: String?
    public var headBranch: String?
    public var headSha: String
    public var status: String
    public var conclusion: String?
    public var htmlUrl: String
    public var updatedAt: String
    public var runAttempt: UInt64?
    public var isBot: Bool

    enum CodingKeys: String, CodingKey {
        case id, name
        case repositoryId = "repository_id"
        case repositoryName = "repository_name"
        case headBranch = "head_branch"
        case headSha = "head_sha"
        case status, conclusion
        case htmlUrl = "html_url"
        case updatedAt = "updated_at"
        case runAttempt = "run_attempt"
        case isBot = "is_bot"
    }

    public init(
        id: UInt64,
        repositoryId: UInt64,
        repositoryName: String,
        name: String? = nil,
        headBranch: String? = nil,
        headSha: String = "",
        status: String,
        conclusion: String? = nil,
        htmlUrl: String,
        updatedAt: String,
        runAttempt: UInt64? = 1,
        isBot: Bool = false
    ) {
        self.id = id
        self.repositoryId = repositoryId
        self.repositoryName = repositoryName
        self.name = name
        self.headBranch = headBranch
        self.headSha = headSha
        self.status = status
        self.conclusion = conclusion
        self.htmlUrl = htmlUrl
        self.updatedAt = updatedAt
        self.runAttempt = runAttempt
        self.isBot = isBot
    }
}

public struct GithubCiSnapshot: Codable, Equatable, Sendable {
    public var enabled: Bool
    public var refreshing: Bool
    public var filterBots: Bool
    public var monitoredRepositories: [String]
    public var account: GithubCiAccount?
    public var repositories: [GithubCiRepository]
    public var runs: [GithubCiRun]
    public var error: String?

    enum CodingKeys: String, CodingKey {
        case enabled, refreshing
        case filterBots = "filter_bots"
        case monitoredRepositories = "monitored_repositories"
        case account, repositories, runs, error
    }

    public init(
        enabled: Bool = false,
        refreshing: Bool = false,
        filterBots: Bool = true,
        monitoredRepositories: [String] = [],
        account: GithubCiAccount? = nil,
        repositories: [GithubCiRepository] = [],
        runs: [GithubCiRun] = [],
        error: String? = nil
    ) {
        self.enabled = enabled
        self.refreshing = refreshing
        self.filterBots = filterBots
        self.monitoredRepositories = monitoredRepositories
        self.account = account
        self.repositories = repositories
        self.runs = runs
        self.error = error
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        refreshing = try c.decodeIfPresent(Bool.self, forKey: .refreshing) ?? false
        filterBots = try c.decodeIfPresent(Bool.self, forKey: .filterBots) ?? true
        monitoredRepositories = try c.decodeIfPresent([String].self, forKey: .monitoredRepositories) ?? []
        account = try c.decodeIfPresent(GithubCiAccount.self, forKey: .account)
        repositories = try c.decodeIfPresent([GithubCiRepository].self, forKey: .repositories) ?? []
        runs = try c.decodeIfPresent([GithubCiRun].self, forKey: .runs) ?? []
        error = try c.decodeIfPresent(String.self, forKey: .error)
    }
}

import AppKit
import SwiftUI

private extension View {
    /// Pointer feedback for the button styles below; the fade is skipped when motion is reduced.
    func trackingHover(_ hovered: Binding<Bool>) -> some View {
        onHover { hovered.wrappedValue = $0 }
            .animation(
                AccessibilityMotionObserver.shared.reduceMotion ? nil : .easeOut(duration: 0.12),
                value: hovered.wrappedValue
            )
    }
}

// MARK: - Full-Rectangle Hit-Target Button Styles (Never bare .plain)

struct PrimaryButtonStyle: ButtonStyle {
    init() {}

    func makeBody(configuration: Configuration) -> some View {
        InnerBody(configuration: configuration)
    }

    private struct InnerBody: View {
        @Environment(\.agentHubPalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        @State private var hovered = false
        let configuration: Configuration

        var body: some View {
            configuration.label
                .font(DesignFonts.body(13, weight: .medium))
                .foregroundStyle(palette.buttonFg.color)
                .padding(.horizontal, 12)
                .frame(minHeight: LayoutMetrics.formControlHeight)
                .background(
                    RoundedRectangle(cornerRadius: CornerRadius.control, style: .continuous)
                        .fill((configuration.isPressed || (hovered && isEnabled) ? palette.buttonHover : palette.buttonBg).color)
                        .opacity(configuration.isPressed ? 0.85 : 1.0)
                )
                .contentShape(Rectangle())
                .trackingHover($hovered)
                .opacity(isEnabled ? 1.0 : 0.45)
        }
    }
}

struct SecondaryButtonStyle: ButtonStyle {
    init() {}

    func makeBody(configuration: Configuration) -> some View {
        InnerBody(configuration: configuration)
    }

    private struct InnerBody: View {
        @Environment(\.agentHubPalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        @State private var hovered = false
        let configuration: Configuration

        var body: some View {
            configuration.label
                .font(DesignFonts.body(13, weight: .medium))
                .foregroundStyle(palette.textPrimary.color)
                .padding(.horizontal, 12)
                .frame(minHeight: LayoutMetrics.formControlHeight)
                .background(
                    RoundedRectangle(cornerRadius: CornerRadius.control, style: .continuous)
                        .fill((configuration.isPressed ? palette.selected : hovered && isEnabled ? palette.hover : palette.elevated).color)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: CornerRadius.control, style: .continuous)
                        .strokeBorder(palette.borderStrong.color, lineWidth: 1)
                )
                .contentShape(Rectangle())
                .trackingHover($hovered)
                .opacity(isEnabled ? 1.0 : 0.45)
        }
    }
}

struct DangerButtonStyle: ButtonStyle {
    var soft: Bool

    init(soft: Bool = false) {
        self.soft = soft
    }

    func makeBody(configuration: Configuration) -> some View {
        InnerBody(configuration: configuration, soft: soft)
    }

    private struct InnerBody: View {
        @Environment(\.agentHubPalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        @State private var hovered = false
        let configuration: Configuration
        let soft: Bool

        var body: some View {
            let fg = soft ? palette.errFg : palette.buttonFg
            let bg = soft ? palette.errBg : palette.errFg
            let border = soft ? palette.errBorder : palette.errFg
            return configuration.label
                .font(DesignFonts.body(13, weight: .medium))
                .foregroundStyle(fg.color)
                .padding(.horizontal, 12)
                .frame(minHeight: LayoutMetrics.formControlHeight)
                .background(
                    RoundedRectangle(cornerRadius: CornerRadius.control, style: .continuous)
                        .fill(bg.color)
                        .overlay {
                            RoundedRectangle(cornerRadius: CornerRadius.control, style: .continuous)
                                .fill(fg.color.opacity(configuration.isPressed ? 0.16 : hovered && isEnabled ? 0.08 : 0))
                        }
                )
                .overlay(
                    RoundedRectangle(cornerRadius: CornerRadius.control, style: .continuous)
                        .strokeBorder(border.color, lineWidth: 1)
                )
                .contentShape(Rectangle())
                .trackingHover($hovered)
                .opacity(isEnabled ? 1.0 : 0.45)
        }
    }
}

struct IconButtonStyle: ButtonStyle {
    var dimension: CGFloat

    init(dimension: CGFloat = 32) {
        self.dimension = dimension
    }

    func makeBody(configuration: Configuration) -> some View {
        InnerBody(configuration: configuration, dimension: dimension)
    }

    private struct InnerBody: View {
        @Environment(\.agentHubPalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        @State private var hovered = false
        let configuration: Configuration
        let dimension: CGFloat

        var body: some View {
            let highlighted = configuration.isPressed || (hovered && isEnabled)
            configuration.label
                .foregroundStyle((highlighted ? palette.textPrimary : palette.textMuted).color)
                .frame(width: dimension, height: dimension)
                .background(
                    RoundedRectangle(cornerRadius: CornerRadius.control, style: .continuous)
                        .fill(configuration.isPressed ? palette.selected.color : highlighted ? palette.hover.color : Color.clear)
                )
                .contentShape(Rectangle())
                .trackingHover($hovered)
                .opacity(isEnabled ? 1.0 : 0.45)
        }
    }
}

struct FullWidthRowButtonStyle: ButtonStyle {
    var selected: Bool
    var multiSelected: Bool
    var cornerRadius: CGFloat

    init(selected: Bool = false, multiSelected: Bool = false, cornerRadius: CGFloat = CornerRadius.control) {
        self.selected = selected
        self.multiSelected = multiSelected
        self.cornerRadius = cornerRadius
    }

    func makeBody(configuration: Configuration) -> some View {
        InnerBody(
            configuration: configuration,
            selected: selected,
            multiSelected: multiSelected,
            cornerRadius: cornerRadius
        )
    }

    private struct InnerBody: View {
        @Environment(\.agentHubPalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        @State private var hovered = false
        let configuration: Configuration
        let selected: Bool
        let multiSelected: Bool
        let cornerRadius: CGFloat

        var body: some View {
            let fillColor: Color = if multiSelected {
                palette.accentSoft.color
            } else if selected {
                palette.selected.color
            } else if configuration.isPressed || (hovered && isEnabled) {
                palette.hover.color
            } else {
                Color.clear
            }

            configuration.label
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(
                    RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                        .fill(fillColor)
                )
                .overlay {
                    if multiSelected {
                        RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                            .strokeBorder(palette.accent.color, lineWidth: 1.5)
                    }
                }
                .overlay(alignment: .leading) {
                    if selected && !multiSelected {
                        UnevenLeadingAccentBar(color: palette.accent.color, width: 2.5, cornerRadius: cornerRadius)
                    }
                }
                .clipShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
                .contentShape(Rectangle())
                .trackingHover($hovered)
                .opacity(isEnabled ? 1.0 : 0.45)
        }
    }
}

// MARK: - 38x22pt Capsule Switch

struct CapsuleSwitch: View {
    @Environment(\.agentHubPalette) private var palette
    @Environment(\.isEnabled) private var isEnabled
    @Binding var isOn: Bool
    var accessibilityLabel: String

    init(isOn: Binding<Bool>, label: String = "") {
        self._isOn = isOn
        self.accessibilityLabel = label
    }

    var body: some View {
        Button {
            isOn.toggle()
        } label: {
            ZStack(alignment: isOn ? .trailing : .leading) {
                Capsule(style: .continuous)
                    .fill((isOn ? palette.accent : palette.trackOff).color)
                    .overlay {
                        if !isOn {
                            Capsule(style: .continuous)
                                .strokeBorder(palette.textMuted.color, lineWidth: 1)
                        }
                    }
                    .frame(width: 38, height: 22)
                Circle()
                    .fill(
                        (isOn && palette.scheme == .dark
                            ? RGBAColor(hex: 0x111318)
                            : RGBAColor(hex: 0xFFFFFF)
                        ).color
                    )
                    .frame(width: 18, height: 18)
                    .shadow(color: Color.black.opacity(0.28), radius: 1.5, x: 0, y: 1)
                    .padding(.horizontal, 2)
            }
            .frame(width: 38, height: 22)
            .contentShape(Rectangle())
        }
        .buttonStyle(PlainHitButtonStyle())
        .opacity(isEnabled ? 1.0 : 0.48)
        .accessibilityLabel(accessibilityLabel)
        .accessibilityValue(isOn ? "已开启" : "已关闭")
    }
}

struct PlainHitButtonStyle: ButtonStyle {
    init() {}
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .contentShape(Rectangle())
    }
}

// MARK: - Status Chips, Metrics, Panels & RunningIndicator

public enum StatusChipTone: String, Sendable {
    case neutral
    case muted
    case info
    case success
    case warning
    case danger
}

struct StatusChip: View {
    @Environment(\.agentHubPalette) private var palette
    let text: String
    var tone: StatusChipTone

    init(_ text: String, tone: StatusChipTone = .neutral) {
        self.text = text
        self.tone = tone
    }

    var body: some View {
        let colors: (fg: RGBAColor, bg: RGBAColor, border: RGBAColor) = switch tone {
        case .success: (palette.okFg, palette.okBg, palette.okBorder)
        case .warning: (palette.warnFg, palette.warnBg, palette.warnBorder)
        case .danger: (palette.errFg, palette.errBg, palette.errBorder)
        case .info: (palette.accent, palette.accentSoft, palette.accentBorder)
        case .neutral, .muted: (palette.textMuted, palette.elevated, palette.borderStrong)
        }
        Text(text)
            .font(DesignFonts.body(12, weight: .medium))
            .foregroundStyle(colors.fg.color)
            .lineLimit(1)
            .padding(.horizontal, 9)
            .padding(.vertical, 3)
            .background(Capsule(style: .continuous).fill(colors.bg.color))
            .overlay(Capsule(style: .continuous).strokeBorder(colors.border.color, lineWidth: 1))
    }
}

/// Panel and row summaries carry at most one status chip; everything else is quiet text.
struct StatusSummaryView: View {
    struct Content: Equatable {
        var chip: String?
        var tone: StatusChipTone = .neutral
        var details: [String] = []

        /// `counts` runs from most to least severe: the first non-zero entry becomes the chip and zeros disappear.
        static func counts(_ counts: [(label: String, count: Int, tone: StatusChipTone)]) -> Content {
            let present = counts.filter { $0.count > 0 }
            guard let first = present.first else { return Content() }
            return Content(
                chip: "\(first.label) \(first.count)",
                tone: first.tone,
                details: present.dropFirst().map { "\($0.label) \($0.count)" }
            )
        }
    }

    @Environment(\.agentHubPalette) private var palette
    let content: Content

    init(_ content: Content) { self.content = content }

    var body: some View {
        if let chip = content.chip {
            StatusChip(chip, tone: content.tone)
        }
        if !content.details.isEmpty {
            Text(content.details.joined(separator: " · "))
                .font(DesignFonts.body(12))
                .foregroundStyle(palette.textMuted.color)
                .lineLimit(1)
                .truncationMode(.middle)
        }
    }
}

/// Title of a full-width page, as tall as the header controls beside it.
struct ConsolePageTitle: View {
    @Environment(\.agentHubPalette) private var palette
    let text: String

    init(_ text: String) { self.text = text }

    var body: some View {
        Text(text)
            .font(DesignFonts.body(22, weight: .semibold))
            .foregroundStyle(palette.textPrimary.color)
            .frame(minHeight: 32)
    }
}

extension View {
    /// Centered column shared by the full-width pages, so their titles start at the same height.
    func consolePageColumn(isNarrow: Bool) -> some View {
        frame(maxWidth: LayoutMetrics.consolePageMaxWidth, alignment: .leading)
            .padding(.vertical, isNarrow ? 16 : 20)
            .padding(.horizontal, isNarrow ? 14 : 32)
            .frame(maxWidth: .infinity)
    }
}

struct PanelCard<HeaderAction: View, Content: View>: View {
    @Environment(\.agentHubPalette) private var palette
    let title: String
    var icon: LucideIconName?
    @ViewBuilder let headerAction: () -> HeaderAction
    @ViewBuilder let content: () -> Content

    init(
        title: String,
        icon: LucideIconName? = nil,
        @ViewBuilder headerAction: @escaping () -> HeaderAction = { EmptyView() },
        @ViewBuilder content: @escaping () -> Content
    ) {
        self.title = title
        self.icon = icon
        self.headerAction = headerAction
        self.content = content
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 8) {
                if let icon {
                    LucideIcon(icon, size: 18)
                        .foregroundStyle(palette.textMuted.color)
                }
                Text(title)
                    .font(DesignFonts.body(14, weight: .semibold))
                    .foregroundStyle(palette.textPrimary.color)
                Spacer(minLength: 8)
                headerAction()
            }
            content()
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: CornerRadius.panel, style: .continuous)
                .fill(palette.surface.color)
                .shadow(
                    color: palette.shadow1.color.color,
                    radius: palette.shadow1.radius,
                    x: palette.shadow1.x,
                    y: palette.shadow1.y
                )
        )
        .overlay(
            RoundedRectangle(cornerRadius: CornerRadius.panel, style: .continuous)
                .strokeBorder(palette.borderSubtle.color, lineWidth: 1)
        )
    }
}

struct CollapsiblePanelCard<SummaryBadges: View, HeaderTrailing: View, Content: View>: View {
    @Environment(\.agentHubPalette) private var palette
    let title: String
    var icon: LucideIconName?
    @Binding var isExpanded: Bool
    var hasBody: Bool
    @ViewBuilder let summaryBadges: () -> SummaryBadges
    @ViewBuilder let headerTrailing: () -> HeaderTrailing
    @ViewBuilder let content: () -> Content

    init(
        title: String,
        icon: LucideIconName? = nil,
        isExpanded: Binding<Bool>,
        hasBody: Bool = true,
        @ViewBuilder summaryBadges: @escaping () -> SummaryBadges = { EmptyView() },
        @ViewBuilder headerTrailing: @escaping () -> HeaderTrailing = { EmptyView() },
        @ViewBuilder content: @escaping () -> Content
    ) {
        self.title = title
        self.icon = icon
        self._isExpanded = isExpanded
        self.hasBody = hasBody
        self.summaryBadges = summaryBadges
        self.headerTrailing = headerTrailing
        self.content = content
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Button {
                    isExpanded.toggle()
                } label: {
                    HStack(spacing: 8) {
                        LucideIcon(isExpanded ? .chevronDown : .chevronRight, size: 15)
                            .foregroundStyle(palette.textMuted.color)
                        if let icon {
                            LucideIcon(icon, size: 17)
                                .foregroundStyle(palette.textMuted.color)
                        }
                        Text(title)
                            .font(DesignFonts.body(14, weight: .semibold))
                            .foregroundStyle(palette.textPrimary.color)
                            .lineLimit(1)
                        summaryBadges()
                        Spacer(minLength: 4)
                    }
                    .frame(maxWidth: .infinity, minHeight: 48, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(PlainHitButtonStyle())

                headerTrailing()
                    .padding(.vertical, 6)
            }
            .padding(.horizontal, 16)
            .frame(minHeight: 48)

            if isExpanded && hasBody {
                Rectangle()
                    .fill(palette.borderSubtle.color)
                    .frame(height: 1)
                VStack(alignment: .leading, spacing: 12) {
                    content()
                }
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: CornerRadius.panel, style: .continuous)
                .fill(palette.surface.color)
                .shadow(
                    color: palette.shadow1.color.color,
                    radius: palette.shadow1.radius,
                    x: palette.shadow1.x,
                    y: palette.shadow1.y
                )
        )
        .overlay(
            RoundedRectangle(cornerRadius: CornerRadius.panel, style: .continuous)
                .strokeBorder(palette.borderSubtle.color, lineWidth: 1)
        )
    }
}

struct RunningIndicator: View {
    @Environment(\.agentHubPalette) private var palette
    @ObservedObject private var motionObserver = AccessibilityMotionObserver.shared
    @State private var angle: Double = 0
    var size: CGFloat
    var reduceMotionOverride: Bool?

    private var effectiveReduceMotion: Bool {
        reduceMotionOverride ?? motionObserver.reduceMotion
    }

    init(size: CGFloat = 13, reduceMotion: Bool? = nil) {
        self.size = size
        self.reduceMotionOverride = reduceMotion
    }

    var body: some View {
        ZStack {
            // 2pt borderStrong full ring track underneath
            Circle()
                .stroke(palette.borderStrong.color, lineWidth: 2)
            Circle()
                .trim(from: 0, to: 0.28)
                .stroke(
                    palette.accent.color,
                    style: StrokeStyle(lineWidth: 2, lineCap: .round)
                )
                .rotationEffect(.degrees(effectiveReduceMotion ? -90 : angle - 90))
        }
        .frame(width: size, height: size)
        .onAppear {
            restartAnimationIfNeeded()
        }
        .onChange(of: effectiveReduceMotion) { _ in
            restartAnimationIfNeeded()
        }
        .accessibilityLabel("运行中")
    }

    private func restartAnimationIfNeeded() {
        var reset = Transaction()
        reset.disablesAnimations = true
        withTransaction(reset) {
            angle = 0
        }
        guard !effectiveReduceMotion else { return }
        withAnimation(.linear(duration: 0.9).repeatForever(autoreverses: false)) {
            angle = 360
        }
    }
}

// MARK: - Action Feedback, Loading & Empty Placeholders

/// One-shot result of a user action. The identity restarts the timer when the same text repeats.
struct FeedbackNotice: Equatable, Sendable {
    let id = UUID()
    let text: String
    let isError: Bool

    static func success(_ text: String) -> Self { Self(text: text, isError: false) }
    static func failure(_ text: String) -> Self { Self(text: text, isError: true) }

    var visibleNanoseconds: UInt64 { isError ? 6_000_000_000 : 2_000_000_000 }
}

struct FeedbackNoticeText: View {
    @Environment(\.agentHubPalette) private var palette
    @Binding var notice: FeedbackNotice?
    var fontSize: CGFloat = 12

    var body: some View {
        if let current = notice {
            Text(current.text)
                .font(DesignFonts.body(fontSize))
                .foregroundStyle((current.isError ? palette.errFg : palette.okFg).color)
                .lineLimit(2)
                .task(id: current.id) {
                    try? await Task.sleep(nanoseconds: current.visibleNanoseconds)
                    if !Task.isCancelled, notice?.id == current.id { notice = nil }
                }
        }
    }
}

/// Appears only when loading outlasts a glance, so quick reads do not flash a spinner.
struct DelayedLoadingIndicator: View {
    @Environment(\.agentHubPalette) private var palette
    @State private var visible = false
    let text: String

    init(_ text: String) { self.text = text }

    var body: some View {
        HStack(spacing: 8) {
            RunningIndicator(size: 13)
                .accessibilityHidden(true)
            Text(text)
                .font(DesignFonts.body(12))
                .foregroundStyle(palette.textMuted.color)
        }
        .opacity(visible ? 1 : 0)
        .task {
            try? await Task.sleep(nanoseconds: 200_000_000)
            if !Task.isCancelled { visible = true }
        }
    }
}

struct StagePlaceholderView<Icon: View>: View {
    @Environment(\.agentHubPalette) private var palette
    let title: String
    @ViewBuilder let icon: () -> Icon

    var body: some View {
        VStack(spacing: 10) {
            icon()
                .foregroundStyle(palette.textMuted.color)
            Text(title)
                .font(DesignFonts.body(14, weight: .semibold))
                .foregroundStyle(palette.textPrimary.color)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(palette.background.color)
    }
}

// MARK: - Inline Modal Presentation Registry (Blocks Underlying ⌘A Select-All Leak)

private final class WeakNSViewRef {
    weak var view: NSView?
    init(_ view: NSView?) { self.view = view }
}

@MainActor
final class ModalPresentationRegistry {
    static let shared = ModalPresentationRegistry()
    private var activeTokens: Set<UUID> = []
    private var activeContainers: [UUID: WeakNSViewRef] = [:]

    init() {}

    var hasActiveModal: Bool {
        !activeTokens.isEmpty
    }

    func register(_ token: UUID, container: NSView? = nil) {
        activeTokens.insert(token)
        if let container {
            activeContainers[token] = WeakNSViewRef(container)
        }
    }

    func updateContainer(_ container: NSView?, for token: UUID) {
        guard activeTokens.contains(token) else { return }
        if let container {
            activeContainers[token] = WeakNSViewRef(container)
        }
    }

    func unregister(_ token: UUID) {
        activeTokens.remove(token)
        activeContainers.removeValue(forKey: token)
    }

    func isInsideActiveModalContainer(_ responderView: NSView) -> Bool {
        for box in activeContainers.values {
            if let root = box.view, responderView === root || responderView.isDescendant(of: root) {
                return true
            }
        }
        return false
    }
}

struct ModalScopePresenceView: NSViewRepresentable {
    var modalContainer: NSView?

    init(modalContainer: NSView? = nil) {
        self.modalContainer = modalContainer
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeNSView(context: Context) -> NSView {
        let view = NSView(frame: .zero)
        context.coordinator.activate(container: modalContainer)
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        context.coordinator.activate(container: modalContainer)
    }

    static func dismantleNSView(_ nsView: NSView, coordinator: Coordinator) {
        coordinator.deactivate()
    }

    @MainActor
    final class Coordinator {
        let token = UUID()
        var active = false

        func activate(container: NSView?) {
            if !active {
                active = true
                ModalPresentationRegistry.shared.register(token, container: container)
            } else if let container {
                ModalPresentationRegistry.shared.updateContainer(container, for: token)
            }
        }

        func deactivate() {
            guard active else { return }
            active = false
            ModalPresentationRegistry.shared.unregister(token)
        }
    }
}

struct ModalEscapeAndFocusMonitorView: NSViewRepresentable {
    var onEscape: () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(onEscape: onEscape)
    }

    func makeNSView(context: Context) -> NSView {
        let view = NSView(frame: .zero)
        context.coordinator.attach(anchor: view)
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        context.coordinator.onEscape = onEscape
        context.coordinator.attach(anchor: nsView)
    }

    static func dismantleNSView(_ nsView: NSView, coordinator: Coordinator) {
        coordinator.detach()
    }

    @MainActor
    final class Coordinator {
        weak var anchorView: NSView?
        weak var targetWindow: NSWindow?
        weak var savedFirstResponder: NSResponder?
        var didCaptureResponder = false
        var onEscape: () -> Void
        private var monitor: Any?

        init(onEscape: @escaping () -> Void) {
            self.onEscape = onEscape
        }

        func attach(anchor: NSView) {
            anchorView = anchor
            if !didCaptureResponder, let win = anchor.window ?? NSApp.keyWindow {
                didCaptureResponder = true
                targetWindow = win
                savedFirstResponder = win.firstResponder
            }
            guard monitor == nil else { return }
            monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard let self,
                      let win = self.anchorView?.window ?? self.targetWindow,
                      event.window === win
                else { return event }
                let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
                if event.keyCode == 53 && flags.isEmpty {
                    guard !AppInputCompositionGuard.responderHasMarkedText(win.firstResponder) else {
                        return event
                    }
                    self.onEscape()
                    return nil
                }
                return event
            }
        }

        func detach() {
            if let monitor {
                NSEvent.removeMonitor(monitor)
                self.monitor = nil
            }
            if let win = targetWindow ?? anchorView?.window, let resp = savedFirstResponder {
                if let respView = resp as? NSView {
                    if respView.window === win {
                        win.makeFirstResponder(respView)
                    }
                } else if resp === win {
                    win.makeFirstResponder(win)
                }
            }
            savedFirstResponder = nil
            targetWindow = nil
        }
    }
}

// MARK: - Natural Width Wrapping Action Button Row

@available(macOS 13.0, *)
private struct NaturalWrappingRowLayout: Layout {
    var horizontalSpacing: CGFloat
    var verticalSpacing: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let maxW = proposal.width ?? .greatestFiniteMagnitude
        var currentX: CGFloat = 0
        var currentRowHeight: CGFloat = 0
        var totalHeight: CGFloat = 0
        var maxUsedWidth: CGFloat = 0

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if currentX > 0 && currentX + size.width > maxW {
                totalHeight += currentRowHeight + verticalSpacing
                maxUsedWidth = max(maxUsedWidth, currentX - horizontalSpacing)
                currentX = 0
                currentRowHeight = 0
            }
            currentX += size.width + horizontalSpacing
            currentRowHeight = max(currentRowHeight, size.height)
        }
        if currentRowHeight > 0 {
            totalHeight += currentRowHeight
            maxUsedWidth = max(maxUsedWidth, max(0, currentX - horizontalSpacing))
        }
        return CGSize(
            width: proposal.width != nil ? min(maxUsedWidth, maxW) : maxUsedWidth,
            height: totalHeight
        )
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let maxW = max(1, bounds.width)
        var x = bounds.minX
        var y = bounds.minY
        var rowHeight: CGFloat = 0
        var rowItems: [(LayoutSubviews.Element, CGSize)] = []

        func flushRow() {
            guard !rowItems.isEmpty else { return }
            var cx = bounds.minX
            for (item, size) in rowItems {
                let centeredY = y + floor((rowHeight - size.height) / 2.0)
                item.place(
                    at: CGPoint(x: cx, y: centeredY),
                    proposal: ProposedViewSize(width: min(size.width, maxW), height: size.height)
                )
                cx += min(size.width, maxW) + horizontalSpacing
            }
            y += rowHeight + verticalSpacing
            x = bounds.minX
            rowHeight = 0
            rowItems.removeAll(keepingCapacity: true)
        }

        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if !rowItems.isEmpty && (x - bounds.minX) + size.width > maxW {
                flushRow()
            }
            rowItems.append((subview, size))
            x += size.width + horizontalSpacing
            rowHeight = max(rowHeight, size.height)
        }
        flushRow()
    }
}

struct FlowButtonRow<Content: View>: View {
    var spacing: CGFloat
    var lineSpacing: CGFloat
    @ViewBuilder let content: () -> Content

    init(
        spacing: CGFloat = 8,
        lineSpacing: CGFloat = 8,
        @ViewBuilder content: @escaping () -> Content
    ) {
        self.spacing = spacing
        self.lineSpacing = lineSpacing
        self.content = content
    }

    var body: some View {
        if #available(macOS 13.0, *) {
            NaturalWrappingRowLayout(horizontalSpacing: spacing, verticalSpacing: lineSpacing) {
                content()
            }
        } else {
            HStack(spacing: spacing) {
                content()
            }
        }
    }
}

// MARK: - ConfirmDialogOverlay (backdrop click NEVER dismisses; Esc dismisses only when !busy)

struct ConfirmDialogOverlay<Content: View>: View {
    @Environment(\.agentHubPalette) private var palette
    let title: String?
    var busy: Bool
    let onCancel: () -> Void
    @ViewBuilder let content: () -> Content

    init(
        title: String? = nil,
        busy: Bool = false,
        onCancel: @escaping () -> Void,
        @ViewBuilder content: @escaping () -> Content
    ) {
        self.title = title
        self.busy = busy
        self.onCancel = onCancel
        self.content = content
    }

    var body: some View {
        ZStack {
            ModalScopePresenceView()
                .frame(width: 0, height: 0)

            Color.black.opacity(0.55)
                .ignoresSafeArea()
                .contentShape(Rectangle())
                // Intentionally absorbs clicks without dismissing.
                .onTapGesture {}

            VStack(alignment: .leading, spacing: 14) {
                if let title, !title.isEmpty {
                    Text(title)
                        .font(DesignFonts.body(16, weight: .semibold))
                        .foregroundStyle(palette.textPrimary.color)
                }
                content()
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(24)
            .frame(maxWidth: 520, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: CornerRadius.modal, style: .continuous)
                    .fill(palette.elevated.color)
                    .shadow(
                        color: palette.shadow2.color.color,
                        radius: palette.shadow2.radius,
                        x: palette.shadow2.x,
                        y: palette.shadow2.y
                    )
            )
            .overlay(
                RoundedRectangle(cornerRadius: CornerRadius.modal, style: .continuous)
                    .strokeBorder(palette.borderStrong.color, lineWidth: 1)
            )
            .padding(.horizontal, 16)
        }
        .accessibilityElement(children: .contain)
        .onExitCommand {
            if !busy, !AppInputCompositionGuard.responderHasMarkedText() {
                onCancel()
            }
        }
    }
}

@MainActor
enum AppInputCompositionGuard {
    static func responderHasMarkedText(_ responder: NSResponder? = NSApp.keyWindow?.firstResponder) -> Bool {
        (responder as? NSTextInputClient)?.hasMarkedText() == true
    }
}

// MARK: - Top Accent Bar (clipped to container cornerRadius, macOS 12+ safe)

struct UnevenTopAccentBar: View {
    let color: Color
    var height: CGFloat
    var cornerRadius: CGFloat

    init(color: Color, height: CGFloat = 2.5, cornerRadius: CGFloat = CornerRadius.panel) {
        self.color = color
        self.height = height
        self.cornerRadius = cornerRadius
    }

    var body: some View {
        VStack(spacing: 0) {
            Rectangle()
                .fill(color)
                .frame(height: height)
            Spacer(minLength: 0)
        }
        .clipShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
        .allowsHitTesting(false)
    }
}

// MARK: - Native Menus

struct SessionMenuAction: Identifiable {
    let id: String
    let label: String
    let icon: LucideIconName?
    let danger: Bool
    let disabled: Bool
    let selected: Bool
    /// Starts a new separator-delimited section; destructive entries always get their own.
    let startsSection: Bool
    /// Why the entry is disabled, or detail its label leaves out. Shown as the item's tooltip.
    let reason: String?
    let run: () -> Void

    init(
        id: String,
        label: String,
        icon: LucideIconName? = nil,
        danger: Bool = false,
        disabled: Bool = false,
        selected: Bool = false,
        startsSection: Bool = false,
        reason: String? = nil,
        run: @escaping () -> Void
    ) {
        self.id = id
        self.label = label
        self.icon = icon
        self.danger = danger
        self.disabled = disabled
        self.selected = selected
        self.startsSection = startsSection
        self.reason = reason
        self.run = run
    }
}

@MainActor
enum NativeMenu {
    static func build(_ actions: [SessionMenuAction]) -> NSMenu {
        let menu = NSMenu()
        menu.autoenablesItems = false
        for (index, action) in actions.enumerated() {
            if index > 0, action.startsSection || action.danger != actions[index - 1].danger {
                menu.addItem(.separator())
            }
            menu.addItem(NativeMenuItem(action))
        }
        return menu
    }

    /// Runs the menu to completion; AppKit keeps it on screen and leaves the first responder alone.
    static func popUp(_ actions: [SessionMenuAction], below anchor: NSView, alignRight: Bool = false) {
        guard !actions.isEmpty, anchor.window != nil else { return }
        let menu = build(actions)
        let y: CGFloat = anchor.isFlipped ? anchor.bounds.maxY + 4 : -4
        let x: CGFloat = alignRight ? anchor.bounds.maxX - menu.size.width : 0
        menu.popUp(positioning: nil, at: NSPoint(x: x, y: y), in: anchor)
    }
}

@MainActor
private final class NativeMenuItem: NSMenuItem {
    private let run: () -> Void

    init(_ action: SessionMenuAction) {
        run = action.run
        super.init(title: action.label, action: #selector(invoke), keyEquivalent: "")
        target = self
        identifier = NSUserInterfaceItemIdentifier(action.id)
        isEnabled = !action.disabled
        state = action.selected ? .on : .off
        toolTip = action.reason
        if let icon = action.icon {
            image = Self.image(for: icon, danger: action.danger && !action.disabled)
        }
    }

    @available(*, unavailable)
    required init(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    @objc private func invoke() { run() }

    /// Template images follow the menu's own colors, highlight included; only an enabled destructive entry is tinted.
    private static func image(for icon: LucideIconName, danger: Bool) -> NSImage? {
        let image = LucideVectorCatalog.nsImage(for: icon, size: 15, color: danger ? .systemRed : .black)
        guard !danger, let template = image.copy() as? NSImage else { return image }
        template.isTemplate = true
        return template
    }
}

struct MenuAnchorProbeNSView: NSViewRepresentable {
    @Binding var capturedView: NSView?

    init(capturedView: Binding<NSView?>) {
        self._capturedView = capturedView
    }

    static func resolveAnchorView(_ probeView: NSView) -> NSView {
        if probeView.bounds.isEmpty,
           let sup = probeView.superview,
           !sup.bounds.isEmpty,
           sup.bounds.width <= 400,
           sup.bounds.height <= 120
        {
            return sup
        }
        return probeView
    }

    func makeNSView(context: Context) -> NSView {
        let v = NSView(frame: .zero)
        DispatchQueue.main.async {
            if capturedView !== v {
                capturedView = v
            }
        }
        return v
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        if capturedView !== nsView {
            DispatchQueue.main.async {
                if capturedView !== nsView {
                    capturedView = nsView
                }
            }
        }
    }
}

/// Button that opens a native menu below its label. `NSPopUpButton` would add its own chevron and bezel.
struct AnchoredMenuButton<Label: View>: View {
    var alignRight: Bool = false
    let accessibilityLabel: String
    let actions: () -> [SessionMenuAction]
    @ViewBuilder let label: () -> Label

    @State private var anchorView: NSView?

    var body: some View {
        Button {
            guard let anchorView else { return }
            NativeMenu.popUp(
                actions(),
                below: MenuAnchorProbeNSView.resolveAnchorView(anchorView),
                alignRight: alignRight
            )
        } label: {
            label()
                .background(MenuAnchorProbeNSView(capturedView: $anchorView))
        }
        .buttonStyle(PlainHitButtonStyle())
        .accessibilityLabel(accessibilityLabel)
    }
}

// MARK: - Bounded Inner Scroll View with Boundary & Flyover Momentum Passthrough (macOS 12+)

@MainActor
final class BoundedInnerScrollView: NSScrollView {
    private(set) var trackingInnerGesture = false
    private(set) var trackingInnerMomentum = false

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        drawsBackground = false
        borderType = .noBorder
        autohidesScrollers = true
        hasHorizontalScroller = false
        horizontalScrollElasticity = .none
        verticalScrollElasticity = .none
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    /// Returns `true` when the scroll wheel event should be consumed by this inner scroll view,
    /// or `false` when it should pass through to `nextResponder` (outer page scroll view).
    @discardableResult
    func shouldConsumeVerticalScroll(
        deltaY: CGFloat,
        deltaX: CGFloat = 0,
        phase: NSEvent.Phase,
        momentumPhase: NSEvent.Phase
    ) -> Bool {
        let docH = documentView?.frame.height ?? 0
        let clipH = contentView.bounds.height
        let maxScroll = max(0, docH - clipH)
        guard maxScroll > 0.5 else {
            trackingInnerGesture = false
            trackingInnerMomentum = false
            return false
        }
        if abs(deltaX) > abs(deltaY) && abs(deltaY) < 0.01 {
            return false
        }

        let originY = contentView.bounds.origin.y
        let atTopGoingUp = deltaY > 0 && originY <= 0.5
        let atBottomGoingDown = deltaY < 0 && originY >= maxScroll - 0.5
        let atBoundaryOutward = atTopGoingUp || atBottomGoingDown

        if momentumPhase != [] {
            if momentumPhase == .began {
                trackingInnerMomentum = trackingInnerGesture && !atBoundaryOutward
                trackingInnerGesture = false
            }
            guard trackingInnerMomentum, !atBoundaryOutward else {
                trackingInnerMomentum = false
                return false
            }
            if momentumPhase == .ended || momentumPhase == .cancelled {
                trackingInnerMomentum = false
            }
            return true
        }

        if phase == .began || phase == .mayBegin {
            trackingInnerGesture = false
            trackingInnerMomentum = false
            if deltaY == 0 {
                return true
            }
        }
        if phase == .cancelled {
            trackingInnerGesture = false
            trackingInnerMomentum = false
            return false
        }
        if atBoundaryOutward {
            trackingInnerGesture = false
            return false
        }
        if abs(deltaY) > 0.001 {
            trackingInnerGesture = true
        }
        return true
    }

    override func scrollWheel(with event: NSEvent) {
        let consumeInner = shouldConsumeVerticalScroll(
            deltaY: event.scrollingDeltaY,
            deltaX: event.scrollingDeltaX,
            phase: event.phase,
            momentumPhase: event.momentumPhase
        )
        if consumeInner {
            super.scrollWheel(with: event)
        } else {
            nextResponder?.scrollWheel(with: event)
        }
    }
}

@MainActor
private final class BoundedHostingView<Content: View>: NSHostingView<Content> {
    var onIntrinsicSizeInvalidated: (() -> Void)?

    override func invalidateIntrinsicContentSize() {
        super.invalidateIntrinsicContentSize()
        onIntrinsicSizeInvalidated?()
    }
}

@MainActor
private final class FlippedBoundedDocumentView: NSView {
    override var isFlipped: Bool { true }
}

@MainActor
final class BoundedPassthroughContainerView<Content: View>: NSView {
    let scrollView = BoundedInnerScrollView(frame: .zero)
    private let documentContainer = FlippedBoundedDocumentView(frame: .zero)
    fileprivate let hostingView: BoundedHostingView<Content>
    private var widthConstraint: NSLayoutConstraint?
    var maxHeight: CGFloat {
        didSet {
            if abs(maxHeight - oldValue) > 0.5 {
                remeasureAndSync(forceInvalidate: true)
            }
        }
    }
    private(set) var measuredContentHeight: CGFloat = 1
    private var clampedHeight: CGFloat = 1
    private var lastMeasuredWidth: CGFloat = 0
    private var isMeasuring = false

    override var isFlipped: Bool { true }

    init(rootView: Content, maxHeight: CGFloat) {
        self.maxHeight = max(1, maxHeight)
        self.hostingView = BoundedHostingView(rootView: rootView)
        super.init(frame: .zero)
        setContentHuggingPriority(.defaultLow, for: .horizontal)
        setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        setContentHuggingPriority(.required, for: .vertical)
        setContentCompressionResistancePriority(.required, for: .vertical)

        hostingView.translatesAutoresizingMaskIntoConstraints = false
        documentContainer.addSubview(hostingView)
        let wc = hostingView.widthAnchor.constraint(equalToConstant: 480)
        NSLayoutConstraint.activate([
            hostingView.topAnchor.constraint(equalTo: documentContainer.topAnchor),
            hostingView.leadingAnchor.constraint(equalTo: documentContainer.leadingAnchor),
            wc,
        ])
        self.widthConstraint = wc

        scrollView.documentView = documentContainer
        addSubview(scrollView)

        hostingView.onIntrinsicSizeInvalidated = { [weak self] in
            self?.remeasureAndSync(forceInvalidate: false)
        }
        remeasureAndSync(forceInvalidate: true)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var intrinsicContentSize: NSSize {
        NSSize(width: NSView.noIntrinsicMetric, height: clampedHeight)
    }

    func update(rootView: Content, maxHeight: CGFloat) {
        self.maxHeight = max(1, maxHeight)
        hostingView.rootView = rootView
        remeasureAndSync(forceInvalidate: false)
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        scrollView.frame = bounds
        scrollView.tile()
        let clipW = effectiveClipWidth(fallback: newSize.width)
        if newSize.width > 1 && (abs(newSize.width - lastMeasuredWidth) > 0.5 || abs((widthConstraint?.constant ?? 0) - clipW) > 0.5) {
            remeasureAndSync(forceInvalidate: false)
        } else {
            syncDocumentFrame(for: max(1, clipW))
        }
    }

    override func layout() {
        super.layout()
        scrollView.frame = bounds
        scrollView.tile()
        let clipW = max(1, effectiveClipWidth(fallback: bounds.width))
        if let widthConstraint, abs(widthConstraint.constant - clipW) > 0.5 {
            widthConstraint.constant = clipW
            hostingView.layoutSubtreeIfNeeded()
            measuredContentHeight = max(1, ceil(hostingView.fittingSize.height))
        }
        syncDocumentFrame(for: clipW)
    }

    private func effectiveClipWidth(fallback: CGFloat) -> CGFloat {
        let clipW = scrollView.contentView.bounds.width
        if scrollView.frame.width > 1 && clipW > 1 {
            return clipW
        }
        return fallback
    }

    private func syncDocumentFrame(for width: CGFloat) {
        let docH = max(measuredContentHeight, scrollView.contentView.bounds.height)
        let target = NSRect(x: 0, y: 0, width: width, height: docH)
        if abs(documentContainer.frame.width - target.width) > 0.5 || abs(documentContainer.frame.height - target.height) > 0.5 {
            documentContainer.frame = target
        }
    }

    private func remeasureAndSync(forceInvalidate: Bool) {
        guard !isMeasuring else { return }
        isMeasuring = true
        defer { isMeasuring = false }

        let outerWidth = bounds.width > 1 ? bounds.width : (lastMeasuredWidth > 1 ? lastMeasuredWidth : 640)
        lastMeasuredWidth = outerWidth
        var targetWidth = effectiveClipWidth(fallback: outerWidth)
        if let widthConstraint, abs(widthConstraint.constant - targetWidth) > 0.5 {
            widthConstraint.constant = targetWidth
        }
        hostingView.layoutSubtreeIfNeeded()
        var rawHeight = max(1, ceil(hostingView.fittingSize.height))
        let needsScroller = rawHeight > maxHeight + 0.5
        if scrollView.hasVerticalScroller != needsScroller {
            scrollView.hasVerticalScroller = needsScroller
        }
        if bounds.width > 1 {
            scrollView.tile()
            let updatedClipWidth = effectiveClipWidth(fallback: outerWidth)
            if abs(updatedClipWidth - targetWidth) > 0.5 {
                targetWidth = updatedClipWidth
                widthConstraint?.constant = targetWidth
                hostingView.layoutSubtreeIfNeeded()
                rawHeight = max(1, ceil(hostingView.fittingSize.height))
            }
        }
        measuredContentHeight = rawHeight
        let nextClamped = min(rawHeight, maxHeight)
        syncDocumentFrame(for: targetWidth)
        if forceInvalidate || abs(nextClamped - clampedHeight) > 0.5 {
            clampedHeight = nextClamped
            invalidateIntrinsicContentSize()
        }
    }
}

struct BoundedPassthroughScrollView<Content: View>: NSViewRepresentable {
    var maxHeight: CGFloat
    let content: Content

    init(maxHeight: CGFloat, @ViewBuilder content: () -> Content) {
        self.maxHeight = maxHeight
        self.content = content()
    }

    func makeNSView(context: Context) -> BoundedPassthroughContainerView<Content> {
        BoundedPassthroughContainerView(rootView: content, maxHeight: maxHeight)
    }

    func updateNSView(_ nsView: BoundedPassthroughContainerView<Content>, context: Context) {
        nsView.update(rootView: content, maxHeight: maxHeight)
    }
}

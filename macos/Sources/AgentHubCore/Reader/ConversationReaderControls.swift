import AppKit
import SwiftUI

// MARK: - AppKit NSTableView Coordinator with Deterministic 0.0pt Scroll Anchor Lock

/// Row that acts as a button: a disclosure header, or a link to a subagent.
@MainActor
final class ReaderActionRowView: NSView {
    var onTap: (() -> Void)?
    /// Finds this header again after toggling has rebuilt its row.
    private(set) var disclosureKey: String?
    private let isEnabled: Bool
    private let restFill: NSColor
    private let hoverFill: NSColor
    private let focusRingColor: NSColor
    private var isExpanded = false
    private var tracking: NSTrackingArea?

    init(
        label: String,
        palette: DesignPalette,
        hoverFill: NSColor,
        restFill: NSColor = .clear,
        cornerRadius: CGFloat = CornerRadius.control,
        isEnabled: Bool = true
    ) {
        self.isEnabled = isEnabled
        self.restFill = restFill
        self.hoverFill = hoverFill
        self.focusRingColor = palette.accent.nsColor
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        wantsLayer = true
        layer?.cornerRadius = cornerRadius
        layer?.backgroundColor = restFill.cgColor
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityLabel(label)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func toggles(
        _ stateKey: String,
        aliases: [String] = [],
        open: Bool,
        in coordinator: ConversationTableCoordinator
    ) {
        disclosureKey = stateKey
        isExpanded = open
        onTap = { [weak coordinator] in
            coordinator?.toggleDisclosurePreservingAnchor(stateKey: stateKey, aliases: aliases, currentlyOpen: open)
        }
    }

    override var acceptsFirstResponder: Bool { isEnabled }
    override var canBecomeKeyView: Bool { isEnabled }

    override func isAccessibilityExpanded() -> Bool {
        isExpanded
    }

    override func accessibilityPerformPress() -> Bool {
        guard isEnabled else { return false }
        onTap?()
        return true
    }

    override func resetCursorRects() {
        super.resetCursorRects()
        if isEnabled {
            addCursorRect(bounds, cursor: .pointingHand)
        }
    }

    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        // A click keeps the keyboard position but, as elsewhere on macOS, draws no ring.
        if ok, NSApp?.currentEvent?.type != .leftMouseDown {
            layer?.borderWidth = 1.5
            layer?.borderColor = focusRingColor.cgColor
        }
        return ok
    }

    override func resignFirstResponder() -> Bool {
        let ok = super.resignFirstResponder()
        if ok {
            layer?.borderWidth = 0
            layer?.borderColor = nil
        }
        return ok
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .activeInActiveApp, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        tracking = area
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        layer?.backgroundColor = restFill.cgColor
    }

    override func mouseEntered(with event: NSEvent) {
        guard isEnabled else { return }
        layer?.backgroundColor = hoverFill.cgColor
    }

    override func mouseExited(with event: NSEvent) {
        layer?.backgroundColor = restFill.cgColor
    }

    override func mouseDown(with event: NSEvent) {
        guard isEnabled else { return }
        layer?.backgroundColor = restFill.cgColor
        onTap?()
    }

    override func keyDown(with event: NSEvent) {
        if isEnabled, [36, 76, 49].contains(event.keyCode) { // Return / Enter / Space
            onTap?()
            return
        }
        super.keyDown(with: event)
    }
}

final class ActionButton: NSButton {
    var onTap: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        isBordered = false
        bezelStyle = .regularSquare
        target = self
        action = #selector(handlePress)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    @objc private func handlePress() {
        onTap?()
    }
}

@MainActor
final class IconFeedbackActionButton: NSButton {
    enum Feedback {
        case success
        case failure
    }

    private(set) var feedback: Feedback?
    var onFeedbackStateChanged: (() -> Void)?
    /// Set for work that can fail: the icon then waits for the outcome instead of confirming the click.
    var operation: (() async -> Bool)?
    private var isRunning = false
    private let dimension: CGFloat
    private let iconSize: CGFloat
    private let idleIcon: LucideIconName
    private let idleColor: NSColor
    private let okColor: NSColor
    private let failureColor: NSColor
    private let baseBg: NSColor
    private let hoverBg: NSColor
    private let onActivate: () -> Void
    private var resetTask: Task<Void, Never>?
    private var tracking: NSTrackingArea?

    init(
        dimension: CGFloat = 30,
        iconSize: CGFloat = 17,
        idleIcon: LucideIconName = .copy,
        palette: DesignPalette,
        borderedSurface: NSColor? = nil,
        borderColor: NSColor? = nil,
        toolTipText: String,
        onActivate: @escaping () -> Void = {}
    ) {
        self.dimension = dimension
        self.iconSize = iconSize
        self.idleIcon = idleIcon
        self.idleColor = palette.textMuted.nsColor
        self.okColor = palette.okFg.nsColor
        self.failureColor = palette.errFg.nsColor
        self.baseBg = borderedSurface ?? .clear
        self.hoverBg = palette.hover.nsColor
        self.onActivate = onActivate
        super.init(frame: NSRect(x: 0, y: 0, width: dimension, height: dimension))
        isBordered = false
        bezelStyle = .regularSquare
        imagePosition = .imageOnly
        wantsLayer = true
        layer?.cornerRadius = CornerRadius.control
        layer?.backgroundColor = baseBg.cgColor
        if let borderColor {
            layer?.borderWidth = 1
            layer?.borderColor = borderColor.cgColor
        }
        toolTip = toolTipText
        setAccessibilityLabel(toolTipText)
        target = self
        action = #selector(handleClick)
        translatesAutoresizingMaskIntoConstraints = false
        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: dimension),
            heightAnchor.constraint(equalToConstant: dimension),
        ])
        refreshIcon()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var acceptsFirstResponder: Bool { isEnabled }
    override var canBecomeKeyView: Bool { isEnabled }

    override func becomeFirstResponder() -> Bool {
        let ok = super.becomeFirstResponder()
        if ok { onFeedbackStateChanged?() }
        return ok
    }

    override func resignFirstResponder() -> Bool {
        let ok = super.resignFirstResponder()
        if ok {
            DispatchQueue.main.async { [weak self] in
                self?.onFeedbackStateChanged?()
            }
        }
        return ok
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseEnteredAndExited, .activeInActiveApp, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) {
        layer?.backgroundColor = hoverBg.cgColor
    }

    override func mouseExited(with event: NSEvent) {
        layer?.backgroundColor = baseBg.cgColor
    }

    @objc func handleClick() {
        guard !isRunning else { return }
        guard let operation else {
            onActivate()
            show(.success)
            return
        }
        isRunning = true
        Task { @MainActor [weak self] in
            let succeeded = await operation()
            self?.isRunning = false
            self?.show(succeeded ? .success : .failure)
        }
    }

    private func show(_ next: Feedback?) {
        resetTask?.cancel()
        feedback = next
        setAccessibilityValue(next.map { $0 == .success ? "已完成" : "失败" })
        refreshIcon()
        onFeedbackStateChanged?()
        guard next != nil else { return }
        resetTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 2_000_000_000)
            guard !Task.isCancelled else { return }
            self?.show(nil)
        }
    }

    private func refreshIcon() {
        let (icon, color): (LucideIconName, NSColor) = switch feedback {
        case .success: (.check, okColor)
        case .failure: (.x, failureColor)
        case nil: (idleIcon, idleColor)
        }
        image = LucideVectorCatalog.nsImage(for: icon, size: iconSize, color: color)
    }
}

@MainActor
final class AppKitRunningRingView: NSView {
    private let size: CGFloat
    private let trackLayer = CAShapeLayer()
    private let arcLayer = CAShapeLayer()
    nonisolated(unsafe) private var accessibilityToken: NSObjectProtocol?
    nonisolated(unsafe) private var occlusionToken: NSObjectProtocol?

    init(size: CGFloat = 13, trackColor: NSColor, accentColor: NSColor) {
        self.size = size
        super.init(frame: NSRect(x: 0, y: 0, width: size, height: size))
        translatesAutoresizingMaskIntoConstraints = false
        wantsLayer = true
        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: size),
            heightAnchor.constraint(equalToConstant: size),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(.progressIndicator)
        setAccessibilityLabel("运行中")

        let boundsRect = CGRect(x: 0, y: 0, width: size, height: size)
        let inset = boundsRect.insetBy(dx: 1.5, dy: 1.5)
        let ringPath = CGPath(ellipseIn: inset, transform: nil)
        trackLayer.frame = boundsRect
        trackLayer.path = ringPath
        trackLayer.fillColor = nil
        trackLayer.strokeColor = trackColor.cgColor
        trackLayer.lineWidth = 2.0

        let arcPath = CGMutablePath()
        arcPath.addArc(
            center: CGPoint(x: boundsRect.midX, y: boundsRect.midY),
            radius: inset.width * 0.5,
            startAngle: 20 * .pi / 180,
            endAngle: 120 * .pi / 180,
            clockwise: false
        )
        arcLayer.bounds = boundsRect
        arcLayer.anchorPoint = CGPoint(x: 0.5, y: 0.5)
        arcLayer.position = CGPoint(x: boundsRect.midX, y: boundsRect.midY)
        arcLayer.path = arcPath
        arcLayer.fillColor = nil
        arcLayer.strokeColor = accentColor.cgColor
        arcLayer.lineWidth = 2.0
        arcLayer.lineCap = .round

        layer?.addSublayer(trackLayer)
        layer?.addSublayer(arcLayer)

        accessibilityToken = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.syncAnimationState()
            }
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        if let accessibilityToken {
            NSWorkspace.shared.notificationCenter.removeObserver(accessibilityToken)
        }
        if let occlusionToken {
            NotificationCenter.default.removeObserver(occlusionToken)
        }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let occlusionToken {
            NotificationCenter.default.removeObserver(occlusionToken)
            self.occlusionToken = nil
        }
        if let win = window {
            occlusionToken = NotificationCenter.default.addObserver(
                forName: NSWindow.didChangeOcclusionStateNotification,
                object: win,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.syncAnimationState()
                }
            }
        }
        syncAnimationState()
    }

    override func viewDidHide() {
        super.viewDidHide()
        syncAnimationState()
    }

    override func viewDidUnhide() {
        super.viewDidUnhide()
        syncAnimationState()
    }

    func syncAnimationState(reduceMotionOverride: Bool? = nil) {
        let reduceMotion = reduceMotionOverride ?? AccessibilityMotionObserver.shared.reduceMotion
        let canSpin: Bool = if let win = window {
            !isHiddenOrHasHiddenAncestor
                && !reduceMotion
                && win.isVisible
                && win.occlusionState.contains(.visible)
        } else {
            false
        }
        if canSpin {
            guard arcLayer.animation(forKey: "spin") == nil else { return }
            let anim = CABasicAnimation(keyPath: "transform.rotation.z")
            anim.fromValue = 0.0
            anim.toValue = -Double.pi * 2.0
            anim.duration = 0.9
            anim.repeatCount = .infinity
            anim.isRemovedOnCompletion = false
            arcLayer.add(anim, forKey: "spin")
        } else {
            arcLayer.removeAnimation(forKey: "spin")
        }
    }
}

@MainActor
final class PassthroughInnerScrollView: NSScrollView {
    let allowsVerticalScroll: Bool

    init(allowsVerticalScroll: Bool) {
        self.allowsVerticalScroll = allowsVerticalScroll
        super.init(frame: .zero)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func scrollWheel(with event: NSEvent) {
        if !allowsVerticalScroll {
            // Horizontal-only code blocks & tables must NEVER trap vertical conversation scrolling!
            if !hasHorizontalScroller || abs(event.scrollingDeltaY) >= abs(event.scrollingDeltaX) {
                nextResponder?.scrollWheel(with: event)
                return
            }
            super.scrollWheel(with: event)
            return
        }

        let docH = documentView?.frame.height ?? 0
        let clipH = contentView.bounds.height
        let maxScroll = max(0, docH - clipH)
        // Forward momentum scrolls or at-boundary vertical scrolls to the outer conversation NSScrollView
        if !hasVerticalScroller || maxScroll <= 0.5 || event.momentumPhase != [] {
            nextResponder?.scrollWheel(with: event)
            return
        }
        let originY = contentView.bounds.origin.y
        if (event.scrollingDeltaY > 0 && originY <= 0.5)
            || (event.scrollingDeltaY < 0 && originY >= maxScroll - 0.5)
        {
            nextResponder?.scrollWheel(with: event)
            return
        }
        super.scrollWheel(with: event)
    }
}

@MainActor
final class ReaderOuterScrollView: NSScrollView {
    weak var coordinator: ConversationTableCoordinator?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        verticalScrollElasticity = .allowed
        horizontalScrollElasticity = .none
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func scrollWheel(with event: NSEvent) {
        coordinator?.handleOuterScrollWheel(
            deltaY: event.scrollingDeltaY,
            phase: event.phase,
            momentumPhase: event.momentumPhase
        )
        super.scrollWheel(with: event)
    }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 126 || event.keyCode == 116 || event.keyCode == 115 {
            coordinator?.handleOuterUpwardKeyNavigation()
        }
        super.keyDown(with: event)
    }
}

// MARK: - SwiftUI Representable Wrapping NSScrollView + Headerless View-Based NSTableView
